//! Conditional listeners (`EventHandler::condition` / `SyncEventHandler::condition`, `Conditional`,
//! `#[handler(condition = ..)]`): a `false` condition skips the event for that listener only.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jaeb::{Conditional, DeadLetter, EventBus, EventBusError, EventHandler, HandlerPanicked, HandlerResult, SubscriptionPolicy, SyncEventHandler};
use tokio::sync::Notify;

#[derive(Clone)]
struct Order {
    amount: u64,
}

fn is_big(order: &Order) -> bool {
    order.amount >= 100
}

fn panics(_: &Order) -> bool {
    panic!("condition exploded")
}

fn counting_sync(calls: &Arc<AtomicUsize>) -> impl Fn(&Order, &EventBus) -> HandlerResult + Send + Sync + 'static {
    let calls = Arc::clone(calls);
    move |_: &Order, _: &EventBus| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn collect_dead_letters(bus: &EventBus) -> Arc<Mutex<Vec<DeadLetter>>> {
    let letters: Arc<Mutex<Vec<DeadLetter>>> = Arc::default();
    let sink = Arc::clone(&letters);
    bus.subscribe_dead_letters(move |dl: &DeadLetter, _: &EventBus| -> HandlerResult {
        sink.lock().expect("lock").push(dl.clone());
        Ok(())
    })
    .expect("subscribe dead letters");
    letters
}

#[tokio::test]
async fn sync_closure_runs_only_when_condition_holds() {
    let bus = EventBus::builder().build().expect("build bus");
    let calls = Arc::new(AtomicUsize::new(0));
    bus.subscribe(Conditional::new(counting_sync(&calls), is_big)).expect("subscribe");

    bus.publish(Order { amount: 5 }).await.expect("publish small");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "small order skipped");
    bus.publish(Order { amount: 500 }).await.expect("publish big");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "big order handled");
}

struct BigOrderAuditor(Arc<AtomicUsize>);

impl EventHandler<Order> for BigOrderAuditor {
    async fn handle(&self, _: &Order, _: &EventBus) -> HandlerResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn condition(&self, order: &Order) -> bool {
        is_big(order)
    }
}

#[tokio::test]
async fn async_struct_and_closure_conditions() {
    let bus = EventBus::builder().build().expect("build bus");
    let (by_struct, by_closure) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let sub = bus.subscribe(BigOrderAuditor(Arc::clone(&by_struct))).expect("subscribe struct");
    assert_eq!(sub.name(), Some("BigOrderAuditor"));
    let counter = Arc::clone(&by_closure);
    bus.subscribe(Conditional::new(
        move |_: Order, _: EventBus| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        },
        |order: &Order| order.amount < 100,
    ))
    .expect("subscribe closure");

    for amount in [1, 2, 300] {
        bus.publish(Order { amount }).await.expect("publish");
    }
    bus.wait_idle().await;
    assert_eq!(by_struct.load(Ordering::SeqCst), 1, "struct condition: only the big order");
    assert_eq!(by_closure.load(Ordering::SeqCst), 2, "closure condition: only the small orders");
}

#[tokio::test]
async fn wrapping_a_struct_handler_requires_both_conditions_and_keeps_its_name() {
    let bus = EventBus::builder().build().expect("build bus");
    let calls = Arc::new(AtomicUsize::new(0));
    let sub = bus
        .subscribe(Conditional::new(BigOrderAuditor(Arc::clone(&calls)), |order: &Order| {
            order.amount.is_multiple_of(2)
        }))
        .expect("subscribe");
    assert_eq!(sub.name(), Some("BigOrderAuditor"));

    for amount in [2, 101, 200] {
        bus.publish(Order { amount }).await.expect("publish");
    }
    bus.wait_idle().await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "only 200 is both big and even");
}

#[tokio::test]
async fn skipped_listener_keeps_the_order_of_the_others() {
    let bus = EventBus::builder().build().expect("build bus");
    let seen: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let record = |label: &'static str| {
        let seen = Arc::clone(&seen);
        move |_: &Order, _: &EventBus| -> HandlerResult {
            seen.lock().expect("lock").push(label);
            Ok(())
        }
    };
    bus.subscribe_with_policy(record("last"), SubscriptionPolicy::default().with_order(3))
        .expect("subscribe last");
    bus.subscribe_with_policy(Conditional::new(record("big"), is_big), SubscriptionPolicy::default().with_order(2))
        .expect("subscribe big");
    bus.subscribe_with_policy(record("first"), SubscriptionPolicy::default().with_order(1))
        .expect("subscribe first");

    bus.publish(Order { amount: 1 }).await.expect("publish small");
    bus.publish(Order { amount: 100 }).await.expect("publish big");
    assert_eq!(*seen.lock().expect("lock"), ["first", "last", "first", "big", "last"]);
}

#[tokio::test]
async fn skipped_async_event_does_not_take_the_listener_slot() {
    let bus = EventBus::builder().build().expect("build bus");
    let (calls, release) = (Arc::new(AtomicUsize::new(0)), Arc::new(Notify::new()));
    let (counter, gate) = (Arc::clone(&calls), Arc::clone(&release));
    bus.subscribe_with_policy(
        Conditional::new(
            move |_: Order, _: EventBus| {
                let (counter, gate) = (Arc::clone(&counter), Arc::clone(&gate));
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    gate.notified().await;
                    Ok(())
                }
            },
            is_big,
        ),
        SubscriptionPolicy::default().with_max_concurrent(1),
    )
    .expect("subscribe");

    // If the skip happened after taking the only slot (or inside a spawned task), the big order would be dropped.
    bus.publish(Order { amount: 1 }).await.expect("publish small");
    bus.publish(Order { amount: 100 }).await.expect("publish big");
    tokio::time::timeout(Duration::from_secs(1), async {
        while calls.load(Ordering::SeqCst) < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the big order runs");

    release.notify_waiters();
    bus.shutdown().await.expect("shutdown");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn skip_is_not_a_failure_and_emits_no_dead_letter() {
    let bus = EventBus::builder().build().expect("build bus");
    let letters = collect_dead_letters(&bus);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    bus.subscribe_with_policy(
        Conditional::new(
            move |_: Order, _: EventBus| {
                counter.fetch_add(1, Ordering::SeqCst);
                async { Err("always fails".into()) }
            },
            is_big,
        ),
        SubscriptionPolicy::default()
            .with_max_retries(2)
            .with_retry_strategy(jaeb::RetryStrategy::Fixed(Duration::ZERO)),
    )
    .expect("subscribe");

    bus.publish(Order { amount: 1 }).await.expect("publish small");
    bus.wait_idle().await;
    assert_eq!(calls.load(Ordering::SeqCst), 0, "skipped: no attempt, no retry");
    assert!(letters.lock().expect("lock").is_empty(), "a skip is not a failure");

    bus.publish(Order { amount: 100 }).await.expect("publish big");
    bus.wait_idle().await;
    assert_eq!(calls.load(Ordering::SeqCst), 3, "matching event: first attempt + 2 retries");
    assert_eq!(letters.lock().expect("lock").len(), 1);
}

#[tokio::test]
async fn panicking_sync_condition_fails_like_a_handler_panic() {
    let bus = EventBus::builder().build().expect("build bus");
    let (handled, later) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    bus.subscribe_with_policy(
        Conditional::new(counting_sync(&handled), panics),
        SubscriptionPolicy::default().with_max_retries(3),
    )
    .expect("subscribe panicking");
    bus.subscribe_with_policy(counting_sync(&later), SubscriptionPolicy::default().with_order(1))
        .expect("subscribe later");

    let err = bus.publish(Order { amount: 1 }).await.expect_err("condition panic fails the publish");
    let EventBusError::HandlerFailed(failure) = err else {
        panic!("expected HandlerFailed, got {err:?}");
    };
    assert_eq!(failure.attempts, 1, "a panic is never retried");
    assert!(failure.permanent, "a panic is permanent");
    let error = &failure.error;
    let panicked = error.downcast_ref::<HandlerPanicked>().expect("a condition panic is a HandlerPanicked");
    assert_eq!(panicked.message(), "condition exploded");
    assert_eq!(handled.load(Ordering::SeqCst), 0, "handler not called");
    assert_eq!(later.load(Ordering::SeqCst), 0, "later listeners do not run");
}

#[tokio::test]
async fn panicking_async_condition_dead_letters_like_a_handler_panic() {
    let bus = EventBus::builder().build().expect("build bus");
    let letters = collect_dead_letters(&bus);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    bus.subscribe_with_policy(
        Conditional::new(
            move |_: Order, _: EventBus| {
                counter.fetch_add(1, Ordering::SeqCst);
                async { Ok(()) }
            },
            panics,
        ),
        SubscriptionPolicy::default().with_max_retries(3),
    )
    .expect("subscribe");

    bus.publish(Order { amount: 1 }).await.expect("async failures do not fail publish");
    bus.wait_idle().await;
    assert_eq!(calls.load(Ordering::SeqCst), 0, "handler not called");
    let letters = letters.lock().expect("lock");
    assert_eq!(letters.len(), 1);
    assert_eq!(letters[0].attempts, 1, "a panic is never retried");
    assert!(letters[0].permanent);
    let panicked = letters[0]
        .error
        .downcast_ref::<HandlerPanicked>()
        .expect("a condition panic is a HandlerPanicked");
    assert_eq!(panicked.message(), "condition exploded");
}

struct OrderFailures(Arc<AtomicUsize>);

impl SyncEventHandler<DeadLetter> for OrderFailures {
    fn handle(&self, _: &DeadLetter, _: &EventBus) -> HandlerResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn condition(&self, dl: &DeadLetter) -> bool {
        dl.event.name() == std::any::type_name::<Order>()
    }
}

#[tokio::test]
async fn dead_letter_listener_condition_is_honored() {
    let bus = EventBus::builder().build().expect("build bus");
    let order_failures = Arc::new(AtomicUsize::new(0));
    bus.subscribe_dead_letters(OrderFailures(Arc::clone(&order_failures)))
        .expect("subscribe dead letters");
    bus.subscribe(|_: Order, _: EventBus| async { Err("order failed".into()) })
        .expect("subscribe order");
    bus.subscribe(|_: u32, _: EventBus| async { Err("u32 failed".into()) })
        .expect("subscribe u32");

    bus.publish(Order { amount: 1 }).await.expect("publish order");
    bus.publish(7u32).await.expect("publish u32");
    bus.wait_idle().await;
    assert_eq!(
        order_failures.load(Ordering::SeqCst),
        1,
        "only the Order dead letter passes the condition"
    );
}

#[cfg(feature = "macros")]
mod macros {
    #![allow(deprecated)] // `#[handler]` is deprecated; still tested until removed.

    use super::*;
    use jaeb::{Dep, handler};

    #[derive(Clone)]
    struct Calls(Arc<AtomicUsize>);

    #[handler(condition = is_big)]
    fn sync_big(_: &Order, Dep(calls): Dep<Calls>) -> HandlerResult {
        calls.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    #[handler(condition = super::is_big, order = 1)]
    async fn async_big(_: &Order, Dep(calls): Dep<Calls>) -> HandlerResult {
        calls.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    #[tokio::test]
    async fn handler_macro_condition() {
        let calls = Arc::new(AtomicUsize::new(0));
        let bus = EventBus::builder()
            .deps(jaeb::Deps::new().insert(Calls(Arc::clone(&calls))))
            .handler(SyncBigHandler)
            .handler(AsyncBigHandler)
            .build()
            .expect("build bus");

        bus.publish(Order { amount: 1 }).await.expect("publish small");
        bus.publish(Order { amount: 100 }).await.expect("publish big");
        bus.wait_idle().await;
        assert_eq!(calls.load(Ordering::SeqCst), 2, "each handler ran once, for the big order");
    }
}

fn panics_on_small(order: &Order) -> bool {
    assert!(order.amount >= 100, "small order");
    true
}

#[tokio::test]
async fn panicking_async_condition_is_reported_even_when_listener_is_full() {
    let bus = EventBus::builder().build().expect("build bus");
    let letters = collect_dead_letters(&bus);
    let release = Arc::new(Notify::new());
    let gate = Arc::clone(&release);
    bus.subscribe_with_policy(
        Conditional::new(
            move |_: Order, _: EventBus| {
                let gate = Arc::clone(&gate);
                async move {
                    gate.notified().await;
                    Ok(())
                }
            },
            panics_on_small,
        ),
        // Drop, not wait: a slot taken by the panicked condition would show as a missing dead letter, not a hang.
        SubscriptionPolicy::default().with_max_concurrent(1).with_when_full(jaeb::WhenFull::Drop),
    )
    .expect("subscribe");

    bus.publish(Order { amount: 500 }).await.expect("publish big (holds the only slot)");
    bus.publish(Order { amount: 1 }).await.expect("publish small (condition panics)");
    tokio::time::timeout(Duration::from_secs(5), async {
        while letters.lock().expect("lock").is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("dead letter despite the full listener");
    release.notify_one();
    bus.wait_idle().await;
    let letters = letters.lock().expect("lock");
    assert_eq!(letters.len(), 1, "only the panicked condition failed");
    assert!(letters[0].error.downcast_ref::<HandlerPanicked>().is_some());
}
