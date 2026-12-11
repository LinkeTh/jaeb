use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{DeadLetter, EventBus, EventBusError, HandlerResult, MiddlewareDecision, SubscriptionPolicy, SyncEventHandler, middleware_fn};

#[derive(Debug, PartialEq)]
struct Order(u32);

#[derive(Clone)]
struct Ping;

const WAIT: Duration = Duration::from_secs(5);

fn bus() -> EventBus {
    EventBus::builder().build().expect("build bus")
}

#[tokio::test]
async fn resolves_to_next_published_event() {
    let bus = bus();
    let next = bus.next::<Order>();
    bus.publish(Order(1)).await.expect("publish");
    let event = tokio::time::timeout(WAIT, next).await.expect("timed out").expect("next");
    assert_eq!(*event, Order(1));
}

#[tokio::test]
async fn registered_at_call_not_at_first_poll() {
    let bus = bus();
    let next = bus.next::<Order>();
    // Published (and fully dispatched) before the future is ever polled.
    bus.publish(Order(1)).await.expect("publish 1");
    bus.publish(Order(2)).await.expect("publish 2");
    let event = tokio::time::timeout(WAIT, next).await.expect("timed out").expect("next");
    assert_eq!(*event, Order(1), "takes the first event after the call, not a later one");
}

#[tokio::test]
async fn ignores_events_published_before_the_call() {
    let bus = bus();
    bus.publish(Order(1)).await.expect("publish before");
    let next = bus.next::<Order>();
    bus.publish(Order(2)).await.expect("publish after");
    assert_eq!(*next.await.expect("next"), Order(2));
}

#[tokio::test]
async fn middleware_rejected_event_is_not_seen() {
    let bus = bus();
    bus.add_middleware(middleware_fn(|order: &Order| {
        if order.0 == 0 {
            MiddlewareDecision::Reject("zero".into())
        } else {
            MiddlewareDecision::Continue
        }
    }))
    .expect("middleware");
    let next = bus.next::<Order>();
    let rejected = bus.publish(Order(0)).await;
    assert!(matches!(rejected, Err(EventBusError::MiddlewareRejected { .. })), "got {rejected:?}");
    bus.publish(Order(1)).await.expect("publish");
    assert_eq!(*tokio::time::timeout(WAIT, next).await.expect("timed out").expect("next"), Order(1));
}

struct Failing;

impl SyncEventHandler<Order> for Failing {
    fn handle(&self, _: &Order, _: &EventBus) -> HandlerResult {
        Err("boom".into())
    }
}

#[tokio::test]
async fn failing_sync_listener_does_not_hide_the_event() {
    let bus = bus();
    // Lowest possible order: still runs after the waiter.
    bus.subscribe_with_policy(Failing, SubscriptionPolicy::default().with_order(i32::MIN))
        .expect("subscribe");
    let next = bus.next::<Order>();
    let failed = bus.publish(Order(3)).await;
    assert!(matches!(failed, Err(EventBusError::HandlerFailed(_))), "got {failed:?}");
    assert_eq!(*tokio::time::timeout(WAIT, next).await.expect("timed out").expect("next"), Order(3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_publishes_give_each_waiter_exactly_one_event() {
    let bus = bus();
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&seen);
    bus.subscribe(move |_: &Order, _: &EventBus| -> HandlerResult {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
    .expect("subscribe");

    let waiters: Vec<_> = (0..8).map(|_| bus.next::<Order>()).collect();
    let publishers: Vec<_> = (0..16)
        .map(|i| {
            let bus = bus.clone();
            tokio::spawn(async move { bus.publish(Order(i)).await })
        })
        .collect();
    for publisher in publishers {
        publisher.await.expect("join").expect("publish");
    }
    for waiter in waiters {
        let event = tokio::time::timeout(WAIT, waiter).await.expect("timed out").expect("next");
        assert!(event.0 < 16);
    }
    // Waiters consume nothing: every publish still reached the listener.
    assert_eq!(seen.load(Ordering::SeqCst), 16);
}

#[tokio::test]
async fn dropping_the_future_unregisters_it() {
    let bus = bus();
    let before = format!("{:?}", bus.stats());
    let next = bus.next::<Order>();
    assert_eq!(format!("{:?}", bus.stats()), before, "a waiter is not a listener in stats");
    drop(next);
    assert_eq!(format!("{:?}", bus.stats()), before);
    // A later waiter is unaffected by the dropped one.
    let next = bus.next::<Order>();
    bus.publish(Order(5)).await.expect("publish");
    assert_eq!(*next.await.expect("next"), Order(5));
}

#[tokio::test]
async fn shutdown_while_waiting_resolves_to_stopped() {
    let bus = bus();
    let next = bus.next::<Order>();
    let waiting = tokio::spawn(next);
    tokio::task::yield_now().await;
    bus.shutdown().await.expect("shutdown");
    let result = tokio::time::timeout(WAIT, waiting).await.expect("timed out").expect("join");
    assert!(matches!(result, Err(EventBusError::Stopped)), "got {result:?}");
}

#[tokio::test]
async fn next_after_shutdown_is_stopped() {
    let bus = bus();
    bus.shutdown().await.expect("shutdown");
    let result = bus.next::<Order>().await;
    assert!(matches!(result, Err(EventBusError::Stopped)), "got {result:?}");
}

#[tokio::test]
async fn dropping_every_bus_handle_resolves_to_stopped() {
    let bus = bus();
    let next = bus.next::<Order>();
    drop(bus);
    let result = tokio::time::timeout(WAIT, next).await.expect("timed out");
    assert!(matches!(result, Err(EventBusError::Stopped)), "got {result:?}");
}

#[tokio::test]
async fn reference_event_type_is_rejected() {
    let bus = bus();
    let result = bus.next::<&'static Order>().await;
    assert!(matches!(result, Err(EventBusError::UnsupportedEventType { .. })), "got {result:?}");
}

#[tokio::test]
async fn sees_publish_detached_events() {
    let bus = bus();
    let next = bus.next::<Order>();
    bus.publish_detached(Order(9)).expect("publish_detached");
    assert_eq!(*tokio::time::timeout(WAIT, next).await.expect("timed out").expect("next"), Order(9));
}

#[tokio::test]
async fn sees_dead_letters() {
    let bus = bus();
    bus.subscribe_with_policy(
        |_: Ping, _: EventBus| async { Err::<(), _>("async boom".into()) },
        SubscriptionPolicy::default().with_dead_letter(true),
    )
    .expect("subscribe");
    let next = bus.next::<DeadLetter>();
    bus.publish(Ping).await.expect("publish");
    let dead_letter = tokio::time::timeout(WAIT, next).await.expect("timed out").expect("next");
    assert_eq!(dead_letter.event.name(), std::any::type_name::<Ping>());
}

struct Stuck;

impl jaeb::Middleware<jaeb::AnyEvent> for Stuck {
    async fn process(&self, _: &jaeb::AnyEvent) -> MiddlewareDecision {
        std::future::pending().await
    }
}

#[tokio::test]
async fn timed_out_shutdown_resolves_waiter_held_by_stuck_dispatch() {
    let bus = EventBus::builder()
        .shutdown_timeout(Duration::from_millis(50))
        .build()
        .expect("build bus");
    bus.add_middleware(Stuck).expect("middleware");
    let next = bus.next::<Order>();
    // This dispatch loaded the snapshot holding the waiter and never finishes.
    let stuck = tokio::spawn({
        let bus = bus.clone();
        async move { bus.publish(Order(1)).await }
    });
    tokio::task::yield_now().await;
    let shutdown = bus.shutdown().await;
    assert!(matches!(shutdown, Err(EventBusError::ShutdownTimeout)), "got {shutdown:?}");
    let result = tokio::time::timeout(WAIT, next).await.expect("waiter hung after timed-out shutdown");
    assert!(matches!(result, Err(EventBusError::Stopped)), "got {result:?}");
    stuck.abort();
}

#[tokio::test]
async fn cancelled_shutdown_still_resolves_waiter() {
    let bus = bus();
    let release = Arc::new(tokio::sync::Notify::new());
    let gate = Arc::clone(&release);
    bus.subscribe(move |_: Ping, _: EventBus| {
        let gate = Arc::clone(&gate);
        async move {
            gate.notified().await;
            Ok(())
        }
    })
    .expect("subscribe slow listener");
    bus.publish(Ping).await.expect("publish");
    let next = bus.next::<Order>();

    // The drain waits for the slow listener; the caller gives up on `shutdown` before it ends.
    let cancelled = tokio::time::timeout(Duration::from_millis(20), bus.shutdown()).await;
    assert!(cancelled.is_err(), "shutdown should still be draining");
    assert!(!bus.is_running());

    let result = tokio::time::timeout(WAIT, next).await.expect("waiter hung after a cancelled shutdown");
    assert!(matches!(result, Err(EventBusError::Stopped)), "got {result:?}");
    release.notify_one();
}
