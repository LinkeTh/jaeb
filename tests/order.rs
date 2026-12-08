use std::sync::Arc;
use std::sync::Mutex;

use jaeb::{EventBus, HandlerResult, SubscriptionPolicy, SyncEventHandler};

#[derive(Clone)]
struct OrderEvent;

struct OrderedSync {
    id: usize,
    order: Arc<Mutex<Vec<usize>>>,
}

impl SyncEventHandler<OrderEvent> for OrderedSync {
    fn handle(&self, _event: &OrderEvent, _bus: &EventBus) -> HandlerResult {
        let mut guard = self.order.lock().expect("lock order");
        guard.push(self.id);
        Ok(())
    }
}

#[tokio::test]
async fn sync_lower_order_runs_first() {
    let bus = EventBus::builder().build().expect("valid config");
    let order = Arc::new(Mutex::new(Vec::new()));

    let last = SubscriptionPolicy::default().with_order(10);
    let mid = SubscriptionPolicy::default().with_order(0);
    let first = SubscriptionPolicy::default().with_order(-10);

    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedSync {
                id: 1,
                order: Arc::clone(&order),
            },
            last,
        )
        .expect("subscribe last");

    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedSync {
                id: 2,
                order: Arc::clone(&order),
            },
            first,
        )
        .expect("subscribe first");

    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedSync {
                id: 3,
                order: Arc::clone(&order),
            },
            mid,
        )
        .expect("subscribe mid");

    bus.publish(OrderEvent).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let got = order.lock().expect("lock order").clone();
    assert_eq!(got, vec![2, 3, 1]);
}

#[tokio::test]
async fn sync_equal_order_keeps_registration_order() {
    let bus = EventBus::builder().build().expect("valid config");
    let order = Arc::new(Mutex::new(Vec::new()));

    let p = SubscriptionPolicy::default().with_order(7);

    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedSync {
                id: 1,
                order: Arc::clone(&order),
            },
            p,
        )
        .expect("subscribe 1");

    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedSync {
                id: 2,
                order: Arc::clone(&order),
            },
            p,
        )
        .expect("subscribe 2");

    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedSync {
                id: 3,
                order: Arc::clone(&order),
            },
            p,
        )
        .expect("subscribe 3");

    bus.publish(OrderEvent).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let got = order.lock().expect("lock order").clone();
    assert_eq!(got, vec![1, 2, 3]);
}

#[tokio::test]
async fn subscribe_uses_default_policy_for_sync_handlers() {
    let bus = EventBus::builder()
        .default_subscription_policy(SubscriptionPolicy::default().with_order(-10))
        .build()
        .expect("valid config");
    let order = Arc::new(Mutex::new(Vec::new()));

    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedSync {
                id: 1,
                order: Arc::clone(&order),
            },
            SubscriptionPolicy::default().with_order(10),
        )
        .expect("subscribe 1");

    let _ = bus
        .subscribe::<OrderEvent, _, _>(OrderedSync {
            id: 2,
            order: Arc::clone(&order),
        })
        .expect("subscribe 2");

    bus.publish(OrderEvent).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let got = order.lock().expect("lock order").clone();
    assert_eq!(got, vec![2, 1]);
}

struct OrderedAsync {
    id: usize,
    order: Arc<Mutex<Vec<usize>>>,
}

impl jaeb::EventHandler<OrderEvent> for OrderedAsync {
    async fn handle(&self, _event: &OrderEvent, _bus: &EventBus) -> HandlerResult {
        self.order.lock().expect("lock order").push(self.id);
        Ok(())
    }
}

#[tokio::test]
async fn async_lower_order_spawns_first_and_ties_keep_registration_order() {
    // One permit: each async listener must finish before the next is spawned.
    let bus = EventBus::builder().max_concurrent_async(1).build().expect("valid config");
    let order = Arc::new(Mutex::new(Vec::new()));

    for (id, listener_order) in [(1, 5), (2, 0), (3, -10), (4, 0)] {
        let _ = bus
            .subscribe_with_policy::<OrderEvent, _, _>(
                OrderedAsync {
                    id,
                    order: Arc::clone(&order),
                },
                SubscriptionPolicy::default().with_order(listener_order),
            )
            .expect("subscribe");
    }

    bus.publish(OrderEvent).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let got = order.lock().expect("lock order").clone();
    assert_eq!(got, vec![3, 2, 4, 1]);
}

struct FailingSync;

impl SyncEventHandler<OrderEvent> for FailingSync {
    fn handle(&self, _event: &OrderEvent, _bus: &EventBus) -> HandlerResult {
        Err("sync failed".into())
    }
}

#[tokio::test]
async fn failing_earlier_sync_stops_later_async() {
    let bus = EventBus::builder().build().expect("valid config");
    let order = Arc::new(Mutex::new(Vec::new()));

    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedAsync {
                id: 1,
                order: Arc::clone(&order),
            },
            SubscriptionPolicy::default().with_order(0),
        )
        .expect("subscribe async");
    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(FailingSync, SubscriptionPolicy::default().with_order(-10))
        .expect("subscribe sync");

    let err = bus.publish(OrderEvent).await.expect_err("sync failure must propagate");
    assert!(matches!(err, jaeb::EventBusError::HandlerFailed { .. }), "unexpected error: {err}");
    bus.shutdown().await.expect("shutdown");

    assert!(order.lock().expect("lock order").is_empty(), "later-ordered async listener must not run");
}

#[tokio::test]
async fn earlier_async_runs_despite_failing_sync() {
    let bus = EventBus::builder().build().expect("valid config");
    let order = Arc::new(Mutex::new(Vec::new()));

    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(FailingSync, SubscriptionPolicy::default().with_order(0))
        .expect("subscribe sync");
    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedAsync {
                id: 1,
                order: Arc::clone(&order),
            },
            SubscriptionPolicy::default().with_order(-10),
        )
        .expect("subscribe async");

    let err = bus.publish(OrderEvent).await.expect_err("sync failure must propagate");
    assert!(matches!(err, jaeb::EventBusError::HandlerFailed { .. }), "unexpected error: {err}");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(*order.lock().expect("lock order"), vec![1]);
}

#[tokio::test]
async fn mixed_lower_order_runs_first() {
    // Registered in reverse; a failing sync listener at order 5 cuts off everything ordered after it.
    let bus = EventBus::builder().build().expect("valid config");
    let order = Arc::new(Mutex::new(Vec::new()));

    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedSync {
                id: 4,
                order: Arc::clone(&order),
            },
            SubscriptionPolicy::default().with_order(10),
        )
        .expect("subscribe sync 4");
    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(FailingSync, SubscriptionPolicy::default().with_order(5))
        .expect("subscribe failing");
    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedAsync {
                id: 2,
                order: Arc::clone(&order),
            },
            SubscriptionPolicy::default().with_order(0),
        )
        .expect("subscribe async 2");
    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedSync {
                id: 1,
                order: Arc::clone(&order),
            },
            SubscriptionPolicy::default().with_order(-5),
        )
        .expect("subscribe sync 1");

    let err = bus.publish(OrderEvent).await.expect_err("sync failure must propagate");
    assert!(matches!(err, jaeb::EventBusError::HandlerFailed { .. }), "unexpected error: {err}");
    bus.shutdown().await.expect("shutdown");

    // Sync 1 runs inline before async 2 is spawned; sync 4 (after the failure) never runs.
    assert_eq!(*order.lock().expect("lock order"), vec![1, 2]);
}

#[tokio::test]
async fn mixed_equal_order_keeps_registration_order() {
    let bus = EventBus::builder().build().expect("valid config");
    let order = Arc::new(Mutex::new(Vec::new()));
    let same = SubscriptionPolicy::default().with_order(3);

    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedSync {
                id: 1,
                order: Arc::clone(&order),
            },
            same,
        )
        .expect("subscribe sync 1");
    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedAsync {
                id: 2,
                order: Arc::clone(&order),
            },
            same,
        )
        .expect("subscribe async 2");
    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(FailingSync, same)
        .expect("subscribe failing");
    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedAsync {
                id: 3,
                order: Arc::clone(&order),
            },
            same,
        )
        .expect("subscribe async 3");
    let _ = bus
        .subscribe_with_policy::<OrderEvent, _, _>(
            OrderedSync {
                id: 4,
                order: Arc::clone(&order),
            },
            same,
        )
        .expect("subscribe sync 4");

    let err = bus.publish(OrderEvent).await.expect_err("sync failure must propagate");
    assert!(matches!(err, jaeb::EventBusError::HandlerFailed { .. }), "unexpected error: {err}");
    bus.shutdown().await.expect("shutdown");

    // Listeners registered before the failing one run (in registration order); those after it do not.
    assert_eq!(*order.lock().expect("lock order"), vec![1, 2]);
}
