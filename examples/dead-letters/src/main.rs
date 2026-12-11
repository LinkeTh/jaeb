//! Dead-letter pipeline: terminal failures of async listeners are routed to `DeadLetter` listeners
//! registered with `subscribe_dead_letters`.
//!
//! Dead-letter listeners can be sync or async. They run in their `order`, one after another, awaited inside
//! the failing listener's task (async ones are not spawned separately), so `shutdown` and
//! `publish_and_wait` wait for them. Sync listener failures are not dead-lettered: `publish` returns them.

use std::time::Duration;

use jaeb::{DeadLetter, EventBus, EventHandler, HandlerResult, RetryStrategy, SubscriptionPolicy, SyncEventHandler};

// ── Events ──────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Payment {
    id: u32,
}

// ── Handlers ────────────────────────────────────────────────────────────

/// Always-failing handler to exhaust retries and trigger a dead letter.
struct OnPayment;

impl EventHandler<Payment> for OnPayment {
    async fn handle(&self, event: &Payment, _bus: &EventBus) -> HandlerResult {
        Err(format!("gateway unavailable for payment {}", event.id).into())
    }

    fn name(&self) -> Option<&'static str> {
        Some("payment-handler")
    }
}

/// Sync dead-letter listener: logs the failure and recovers the original payload.
struct DeadLetterSink;

impl SyncEventHandler<DeadLetter> for DeadLetterSink {
    fn handle(&self, dl: &DeadLetter, _bus: &EventBus) -> HandlerResult {
        println!(
            "dead letter: event={}, handler={:?}, attempts={}, permanent={}, error={}",
            dl.event.name(),
            dl.handler_name,
            dl.attempts,
            dl.permanent,
            dl.error
        );
        if let Some(payment) = dl.event.downcast_ref::<Payment>() {
            println!("  original payload: {payment:?}");
        }
        Ok(())
    }
}

/// Async dead-letter listener: e.g. store the failure or page someone (simulated with a sleep).
struct AlertOnDeadLetter;

impl EventHandler<DeadLetter> for AlertOnDeadLetter {
    async fn handle(&self, dl: &DeadLetter, _bus: &EventBus) -> HandlerResult {
        tokio::time::sleep(Duration::from_millis(20)).await;
        println!("alert sent for failed {} ({})", dl.event.name(), dl.subscription_id);
        Ok(())
    }
}

// ── Main ────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    let bus = EventBus::builder().build().expect("valid config");

    // `dead_letter` is on by default; add retries.
    let policy = SubscriptionPolicy::default()
        .with_max_retries(2)
        .with_retry_strategy(RetryStrategy::Fixed(Duration::from_millis(50)));
    bus.subscribe_with_policy(OnPayment, policy).expect("subscribe handler failed");

    // subscribe_dead_letters forces dead_letter=false (no recursion). They run in `order`, ties in registration order.
    bus.subscribe_dead_letters(DeadLetterSink).expect("subscribe dead-letter sink failed");
    bus.subscribe_dead_letters(AlertOnDeadLetter)
        .expect("subscribe async dead-letter listener failed");
    // Async closures work too (they receive a cheap clone: payload and error are `Arc`s).
    bus.subscribe_dead_letters(|dl: DeadLetter, _bus: EventBus| async move {
        println!("closure saw dead letter after {} attempts", dl.attempts);
        Ok(())
    })
    .expect("subscribe dead-letter closure failed");

    bus.publish(Payment { id: 99 }).await.expect("publish failed");

    // `shutdown` waits for the retries and every dead-letter listener, async ones included.
    bus.shutdown().await.expect("shutdown failed");

    println!("done");
}
