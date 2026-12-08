use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::time::Instant;

use jaeb::{EventBus, EventHandler, HandlerResult, RetryStrategy, SubscriptionPolicy, SyncEventHandler};

// ── Event types ──────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Job;

// ── Handlers ─────────────────────────────────────────────────────────

struct FailOnceAsync {
    attempts: Arc<AtomicUsize>,
}

impl EventHandler<Job> for FailOnceAsync {
    async fn handle(&self, _event: &Job, _bus: &EventBus) -> HandlerResult {
        let n = self.attempts.fetch_add(1, Ordering::SeqCst);
        if n == 0 { Err("first attempt fails".into()) } else { Ok(()) }
    }
}

struct AlwaysFailSync {
    attempts: Arc<AtomicUsize>,
}

impl SyncEventHandler<Job> for AlwaysFailSync {
    fn handle(&self, _event: &Job, _bus: &EventBus) -> HandlerResult {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        Err("always fails".into())
    }
}

struct FailNTimesAsync {
    attempts: Arc<AtomicUsize>,
    fail_count: usize,
}

impl EventHandler<Job> for FailNTimesAsync {
    async fn handle(&self, _event: &Job, _bus: &EventBus) -> HandlerResult {
        let n = self.attempts.fetch_add(1, Ordering::SeqCst);
        if n < self.fail_count {
            Err(format!("attempt {n} fails").into())
        } else {
            Ok(())
        }
    }
}

struct AlwaysFailAsync {
    attempts: Arc<AtomicUsize>,
}

impl EventHandler<Job> for AlwaysFailAsync {
    async fn handle(&self, _event: &Job, _bus: &EventBus) -> HandlerResult {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        Err("always fails".into())
    }
}

// ── Tests ────────────────────────────────────────────────────────────

#[tokio::test]
async fn retry_policy_retries_async_handler() {
    let bus = EventBus::builder().build().expect("valid config");
    let attempts = Arc::new(AtomicUsize::new(0));

    let policy = SubscriptionPolicy::default()
        .with_max_retries(1)
        .with_retry_strategy(RetryStrategy::Fixed(Duration::from_millis(1)));

    let _ = bus
        .subscribe_with_policy(
            FailOnceAsync {
                attempts: Arc::clone(&attempts),
            },
            policy,
        )
        .expect("subscribe");

    bus.publish(Job).await.expect("publish");

    // Shutdown drains in-flight async handlers (including retries).
    bus.shutdown().await.expect("shutdown");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn sync_handler_single_attempt_on_failure() {
    let bus = EventBus::builder().build().expect("valid config");
    let attempts = Arc::new(AtomicUsize::new(0));

    // Subscribe with default policy (max_retries: 0) — should succeed.
    let _ = bus
        .subscribe(AlwaysFailSync {
            attempts: Arc::clone(&attempts),
        })
        .expect("subscribe");

    let err = bus.publish(Job).await.expect_err("sync failure propagates");
    assert!(matches!(err, jaeb::EventBusError::HandlerFailed { attempts: 1, .. }), "got {err:?}");
    bus.shutdown().await.expect("shutdown");

    // Default policy has no retries: the sync handler runs exactly once.
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn retry_multiple_attempts() {
    let bus = EventBus::builder().build().expect("valid config");
    let attempts = Arc::new(AtomicUsize::new(0));

    // Fail the first 3, succeed on the 4th → need max_retries=3.
    let policy = SubscriptionPolicy::default()
        .with_max_retries(3)
        .with_retry_strategy(RetryStrategy::Fixed(Duration::from_millis(1)));

    let _ = bus
        .subscribe_with_policy(
            FailNTimesAsync {
                attempts: Arc::clone(&attempts),
                fail_count: 3,
            },
            policy,
        )
        .expect("subscribe");

    bus.publish(Job).await.expect("publish");

    // Shutdown drains in-flight async handlers (including retries).
    bus.shutdown().await.expect("shutdown");
    assert_eq!(attempts.load(Ordering::SeqCst), 4); // 1 initial + 3 retries
}

#[tokio::test(start_paused = true)]
async fn retry_delay_is_respected() {
    let bus = EventBus::builder().build().expect("valid config");
    let attempts = Arc::new(AtomicUsize::new(0));

    let policy = SubscriptionPolicy::default()
        .with_max_retries(1)
        .with_retry_strategy(RetryStrategy::Fixed(Duration::from_millis(50)))
        .with_dead_letter(false);

    let _ = bus
        .subscribe_with_policy(
            AlwaysFailAsync {
                attempts: Arc::clone(&attempts),
            },
            policy,
        )
        .expect("subscribe");

    let start = Instant::now();
    bus.publish(Job).await.expect("publish");

    // Shutdown waits for in-flight tasks (including retry delays).
    bus.shutdown().await.expect("shutdown");
    let elapsed = start.elapsed();

    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(elapsed, Duration::from_millis(50));
}

// ── RetryStrategy tests ──────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn retry_exponential_backoff() {
    let bus = EventBus::builder().build().expect("valid config");
    let attempts = Arc::new(AtomicUsize::new(0));

    // Exponential: base=25ms, max=200ms → delays: 25ms, 50ms (attempts 0,1)
    let policy = SubscriptionPolicy::default()
        .with_max_retries(2)
        .with_retry_strategy(RetryStrategy::Exponential {
            base: Duration::from_millis(25),
            max: Duration::from_millis(200),
        })
        .with_dead_letter(false);

    let _ = bus
        .subscribe_with_policy(
            AlwaysFailAsync {
                attempts: Arc::clone(&attempts),
            },
            policy,
        )
        .expect("subscribe");

    let start = Instant::now();
    bus.publish(Job).await.expect("publish");
    bus.shutdown().await.expect("shutdown");
    let elapsed = start.elapsed();

    assert_eq!(attempts.load(Ordering::SeqCst), 3); // 1 initial + 2 retries
    assert_eq!(elapsed, Duration::from_millis(75));
}

#[tokio::test(start_paused = true)]
async fn retry_exponential_caps_at_max() {
    let bus = EventBus::builder().build().expect("valid config");
    let attempts = Arc::new(AtomicUsize::new(0));

    // Exponential: base=50ms, max=60ms → delays: 50ms, 60ms (capped), 60ms (capped)
    let policy = SubscriptionPolicy::default()
        .with_max_retries(3)
        .with_retry_strategy(RetryStrategy::Exponential {
            base: Duration::from_millis(50),
            max: Duration::from_millis(60),
        })
        .with_dead_letter(false);

    let _ = bus
        .subscribe_with_policy(
            AlwaysFailAsync {
                attempts: Arc::clone(&attempts),
            },
            policy,
        )
        .expect("subscribe");

    let start = Instant::now();
    bus.publish(Job).await.expect("publish");
    bus.shutdown().await.expect("shutdown");
    let elapsed = start.elapsed();

    assert_eq!(attempts.load(Ordering::SeqCst), 4); // 1 initial + 3 retries
    assert_eq!(elapsed, Duration::from_millis(170));
}

#[tokio::test(start_paused = true)]
async fn retry_exponential_with_jitter_is_bounded() {
    let bus = EventBus::builder().build().expect("valid config");
    let attempts = Arc::new(AtomicUsize::new(0));

    // Jitter: base=10ms, max=100ms → delays are random in [0, capped]
    let policy = SubscriptionPolicy::default()
        .with_max_retries(2)
        .with_retry_strategy(RetryStrategy::ExponentialWithJitter {
            base: Duration::from_millis(10),
            max: Duration::from_millis(100),
        })
        .with_dead_letter(false);

    let _ = bus
        .subscribe_with_policy(
            AlwaysFailAsync {
                attempts: Arc::clone(&attempts),
            },
            policy,
        )
        .expect("subscribe");

    let start = Instant::now();
    bus.publish(Job).await.expect("publish");
    bus.shutdown().await.expect("shutdown");
    let elapsed = start.elapsed();

    assert_eq!(attempts.load(Ordering::SeqCst), 3); // 1 initial + 2 retries
    // Jittered delays are in [0, capped]: at most 10 + 20 ms.
    assert!(elapsed <= Duration::from_millis(30), "expected <= 30ms, got {elapsed:?}");
}

#[tokio::test(start_paused = true)]
async fn retry_no_strategy_uses_default_delay() {
    let bus = EventBus::builder().build().expect("valid config");
    let attempts = Arc::new(AtomicUsize::new(0));

    // max_retries with no strategy → 100 ms fixed delay between attempts.
    let policy = SubscriptionPolicy::default().with_max_retries(2).with_dead_letter(false);

    let _ = bus
        .subscribe_with_policy(
            AlwaysFailAsync {
                attempts: Arc::clone(&attempts),
            },
            policy,
        )
        .expect("subscribe");

    let start = tokio::time::Instant::now();
    bus.publish(Job).await.expect("publish");
    bus.shutdown().await.expect("shutdown");
    let elapsed = start.elapsed();

    assert_eq!(attempts.load(Ordering::SeqCst), 3); // 1 initial + 2 retries
    assert!(elapsed >= Duration::from_millis(200), "expected >= 200ms, got {elapsed:?}");
}

#[test]
fn retry_strategy_delay_for_attempt_fixed() {
    let strategy = RetryStrategy::Fixed(Duration::from_millis(42));
    assert_eq!(strategy.delay_for_attempt(0), Duration::from_millis(42));
    assert_eq!(strategy.delay_for_attempt(1), Duration::from_millis(42));
    assert_eq!(strategy.delay_for_attempt(10), Duration::from_millis(42));
}

#[test]
fn retry_strategy_delay_for_attempt_exponential() {
    let strategy = RetryStrategy::Exponential {
        base: Duration::from_millis(10),
        max: Duration::from_millis(100),
    };
    assert_eq!(strategy.delay_for_attempt(0), Duration::from_millis(10)); // 10 * 2^0
    assert_eq!(strategy.delay_for_attempt(1), Duration::from_millis(20)); // 10 * 2^1
    assert_eq!(strategy.delay_for_attempt(2), Duration::from_millis(40)); // 10 * 2^2
    assert_eq!(strategy.delay_for_attempt(3), Duration::from_millis(80)); // 10 * 2^3
    assert_eq!(strategy.delay_for_attempt(4), Duration::from_millis(100)); // capped at max
    assert_eq!(strategy.delay_for_attempt(10), Duration::from_millis(100)); // still capped
}

#[test]
fn retry_strategy_delay_for_attempt_jitter_bounded() {
    let strategy = RetryStrategy::ExponentialWithJitter {
        base: Duration::from_millis(10),
        max: Duration::from_millis(100),
    };
    // Run several attempts and verify each is bounded.
    for attempt in 0..10 {
        let delay = strategy.delay_for_attempt(attempt);
        let exp_cap = std::cmp::min(
            Duration::from_millis(10).saturating_mul(1u32.checked_shl(attempt as u32).unwrap_or(u32::MAX)),
            Duration::from_millis(100),
        );
        assert!(delay <= exp_cap, "attempt {attempt}: {delay:?} > cap {exp_cap:?}");
    }
}

#[tokio::test]
async fn default_policy_with_retries_is_rejected() {
    fn never(_: &(dyn std::error::Error + Send + Sync)) -> bool {
        false
    }
    for policy in [
        SubscriptionPolicy::default().with_max_retries(1),
        SubscriptionPolicy::default().with_retry_strategy(RetryStrategy::Fixed(Duration::from_millis(1))),
        SubscriptionPolicy::default().with_retry_if(never),
    ] {
        let err = EventBus::builder()
            .default_subscription_policy(policy)
            .build()
            .expect_err("retry settings in the default policy must be rejected");
        assert!(
            matches!(
                err,
                jaeb::EventBusError::InvalidConfig {
                    error: jaeb::ConfigError::RetryInDefaultPolicy,
                    ..
                }
            ),
            "got {err:?}"
        );
    }
}

struct FailTwiceSync {
    attempts: Arc<AtomicUsize>,
}

impl SyncEventHandler<Job> for FailTwiceSync {
    fn handle(&self, _event: &Job, _bus: &EventBus) -> HandlerResult {
        let n = self.attempts.fetch_add(1, Ordering::SeqCst);
        if n < 2 { Err(format!("attempt {n} fails").into()) } else { Ok(()) }
    }
}

struct CountDeadLetters(Arc<AtomicUsize>);

impl SyncEventHandler<jaeb::DeadLetter> for CountDeadLetters {
    fn handle(&self, _event: &jaeb::DeadLetter, _bus: &EventBus) -> HandlerResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn sync_handler_retries_then_succeeds_without_dead_letter() {
    let bus = EventBus::builder().build().expect("valid config");
    let attempts = Arc::new(AtomicUsize::new(0));
    let dead_letters = Arc::new(AtomicUsize::new(0));

    let _ = bus
        .subscribe_with_policy(
            FailTwiceSync {
                attempts: Arc::clone(&attempts),
            },
            SubscriptionPolicy::default().with_max_retries(2),
        )
        .expect("subscribe");
    let _ = bus
        .subscribe_dead_letters(CountDeadLetters(Arc::clone(&dead_letters)))
        .expect("subscribe dead letters");

    let start = tokio::time::Instant::now();
    bus.publish(Job).await.expect("publish");
    // Sync retries complete inside publish; no strategy means the 100 ms default delay.
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert!(start.elapsed() >= Duration::from_millis(200), "elapsed: {:?}", start.elapsed());

    bus.shutdown().await.expect("shutdown");
    assert_eq!(dead_letters.load(Ordering::SeqCst), 0);
}

#[test]
fn jitter_with_huge_delays_does_not_overflow() {
    let strategy = RetryStrategy::ExponentialWithJitter {
        base: Duration::MAX,
        max: Duration::MAX,
    };
    for attempt in [0, 1, 64] {
        assert!(strategy.delay_for_attempt(attempt) <= Duration::MAX);
    }
}

#[test]
fn exponential_strategy_with_zero_base_or_max_below_base_is_rejected() {
    let bus = EventBus::builder().build().expect("valid config");
    let ms = Duration::from_millis;
    for strategy in [
        RetryStrategy::Exponential { base: ms(0), max: ms(100) },
        RetryStrategy::ExponentialWithJitter { base: ms(500), max: ms(100) },
    ] {
        let policy = SubscriptionPolicy::default().with_max_retries(2).with_retry_strategy(strategy);
        let err = bus
            .subscribe_with_policy(|_: &Job, _: &EventBus| -> HandlerResult { Ok(()) }, policy)
            .expect_err("invalid exponential strategy must be rejected");
        assert!(
            matches!(
                err,
                jaeb::EventBusError::InvalidConfig {
                    error: jaeb::ConfigError::InvalidRetryStrategy { .. },
                    ..
                }
            ),
            "got {err:?}"
        );
    }
    let ok = SubscriptionPolicy::default()
        .with_max_retries(2)
        .with_retry_strategy(RetryStrategy::Exponential { base: ms(100), max: ms(100) });
    bus.subscribe_with_policy(|_: &Job, _: &EventBus| -> HandlerResult { Ok(()) }, ok)
        .expect("base == max is valid");
}
