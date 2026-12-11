use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jaeb::{EventBus, HandlerResult, SyncEventHandler};

// ── Event / handler types ────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Ping;

struct Counter {
    count: Arc<AtomicUsize>,
}

impl SyncEventHandler<Ping> for Counter {
    fn handle(&self, _event: &Ping, _bus: &EventBus) -> HandlerResult {
        self.count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

// ── Tests ────────────────────────────────────────────────────────────

/// Dropping a guard outside any Tokio runtime still unsubscribes synchronously.
#[test]
fn guard_drop_outside_runtime_unsubscribes() {
    let bus = EventBus::builder().build().expect("valid config");
    let guard = bus
        .subscribe(Counter {
            count: Arc::new(AtomicUsize::new(0)),
        })
        .expect("subscribe")
        .into_guard();
    assert_eq!(bus.stats().total_subscriptions(), 1);

    drop(guard);
    assert_eq!(bus.stats().total_subscriptions(), 0, "guard drop must unsubscribe without a runtime");
}

/// Dropping a `SubscriptionGuard` unsubscribes the listener.
#[tokio::test]
async fn guard_drop_unsubscribes() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    {
        let _guard = bus.subscribe(Counter { count: Arc::clone(&count) }).expect("subscribe").into_guard();

        bus.publish(Ping).await.expect("publish while guarded");
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
    // Guard dropped — listener should be unsubscribed.

    bus.publish(Ping).await.expect("publish after guard drop");
    assert_eq!(count.load(Ordering::SeqCst), 1, "listener should not receive events after guard drop");

    bus.shutdown().await.expect("shutdown");
}

/// `disarm()` prevents the guard from unsubscribing on drop.
#[tokio::test]
async fn disarmed_guard_does_not_unsubscribe() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    {
        let mut guard = bus.subscribe(Counter { count: Arc::clone(&count) }).expect("subscribe").into_guard();

        guard.disarm();
    }
    // Guard dropped but was disarmed — listener should still be active.

    bus.publish(Ping).await.expect("publish after disarmed guard drop");
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "listener should still receive events after disarmed guard drop"
    );

    bus.shutdown().await.expect("shutdown");
}

/// Dropping the guard after shutdown does not panic or hang.
#[tokio::test]
async fn guard_drop_after_shutdown_is_safe() {
    let bus = EventBus::builder().build().expect("valid config");

    let guard = bus
        .subscribe(Counter {
            count: Arc::new(AtomicUsize::new(0)),
        })
        .expect("subscribe")
        .into_guard();

    bus.shutdown().await.expect("shutdown");

    // The guard drop unsubscribes synchronously; the Stopped error is ignored.
    drop(guard);
}

#[test]
fn guard_drop_without_runtime_does_not_panic() {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let guard = runtime.block_on(async {
        let bus = EventBus::builder().build().expect("valid config");
        bus.subscribe(Counter {
            count: Arc::new(AtomicUsize::new(0)),
        })
        .expect("subscribe")
        .into_guard()
    });
    drop(runtime);

    drop(guard);
}

/// `id()` returns `Some` before disarm and `None` after.
#[tokio::test]
async fn guard_id_reflects_state() {
    let bus = EventBus::builder().build().expect("valid config");

    let sub = bus
        .subscribe(Counter {
            count: Arc::new(AtomicUsize::new(0)),
        })
        .expect("subscribe");

    let expected_id = sub.id();
    let mut guard = sub.into_guard();

    assert_eq!(guard.id(), Some(expected_id), "id() should return the subscription ID");

    guard.disarm();
    assert_eq!(guard.id(), None, "id() should return None after disarm");

    bus.shutdown().await.expect("shutdown");
}

struct OwnsGuard {
    _guard: jaeb::SubscriptionGuard,
}

impl SyncEventHandler<Ping> for OwnsGuard {
    fn handle(&self, _event: &Ping, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
}

/// Unsubscribing a listener that owns another listener's guard must not deadlock on the registry lock.
#[test]
fn unsubscribing_listener_that_owns_a_guard_does_not_deadlock() {
    let bus = EventBus::builder().build().expect("valid config");
    let guard_b = bus
        .subscribe(Counter {
            count: Arc::new(AtomicUsize::new(0)),
        })
        .expect("subscribe B")
        .into_guard();
    let sub_a = bus.subscribe(OwnsGuard { _guard: guard_b }).expect("subscribe A");
    assert_eq!(bus.stats().total_subscriptions(), 2);

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(sub_a.unsubscribe());
    });
    let removed = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("unsubscribe must not deadlock when the dropped listener owns a SubscriptionGuard");
    assert!(removed.expect("unsubscribe A"), "A must be removed");
    assert_eq!(bus.stats().total_subscriptions(), 0, "A's guard must have unsubscribed B");
}
