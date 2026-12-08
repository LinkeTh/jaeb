//! A bus that is dropped without `shutdown` must free its listeners (and what they hold).

use std::sync::{Arc, Weak};

use jaeb::{EventBus, EventHandler, HandlerResult, SyncEventHandler};

#[derive(Clone)]
struct Ping;

/// Stands in for a resource a handler owns, e.g. a DB pool.
struct Resource;

struct SyncHolder {
    _resource: Arc<Resource>,
}

impl SyncEventHandler<Ping> for SyncHolder {
    fn handle(&self, _event: &Ping, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
}

struct AsyncHolder {
    _resource: Arc<Resource>,
}

impl EventHandler<Ping> for AsyncHolder {
    async fn handle(&self, _event: &Ping, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
}

#[tokio::test]
async fn dropping_bus_without_shutdown_frees_listener_resources() {
    let resource = Arc::new(Resource);
    let weak: Weak<Resource> = Arc::downgrade(&resource);

    let bus = EventBus::builder().build().expect("valid config");
    let sync_sub = bus
        .subscribe(SyncHolder {
            _resource: Arc::clone(&resource),
        })
        .expect("subscribe sync");
    let async_sub = bus
        .subscribe(AsyncHolder {
            _resource: Arc::clone(&resource),
        })
        .expect("subscribe async");
    let closure_sub = bus
        .subscribe({
            let resource = Arc::clone(&resource);
            move |_event: &Ping, _bus: &EventBus| -> HandlerResult {
                let _ = &resource;
                Ok(())
            }
        })
        .expect("subscribe closure");
    drop(resource);

    bus.publish(Ping).await.expect("publish");
    // Let the spawned async listener finish so it releases its bus handle.
    for _ in 0..100 {
        if bus.stats().in_flight_async == 0 {
            break;
        }
        tokio::task::yield_now().await;
    }

    drop((sync_sub, async_sub, closure_sub));
    drop(bus);
    assert!(
        weak.upgrade().is_none(),
        "listener resources must be freed once every bus handle is dropped"
    );
}

/// Holds its own subscription handles, which must not keep the bus alive.
struct SelfOwning {
    _resource: Arc<Resource>,
    _own: Arc<std::sync::OnceLock<(jaeb::Subscription, jaeb::SubscriptionGuard)>>,
}

impl SyncEventHandler<Ping> for SelfOwning {
    fn handle(&self, _event: &Ping, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
}

#[tokio::test]
async fn listener_owning_its_subscription_does_not_keep_bus_alive() {
    let resource = Arc::new(Resource);
    let weak: Weak<Resource> = Arc::downgrade(&resource);

    let bus = EventBus::builder().build().expect("valid config");
    let own = Arc::new(std::sync::OnceLock::new());
    let sub = bus
        .subscribe(SelfOwning {
            _resource: resource,
            _own: Arc::clone(&own),
        })
        .expect("subscribe");
    assert!(own.set((sub.clone(), sub.into_guard())).is_ok(), "set once");
    drop(own);

    bus.publish(Ping).await.expect("publish");
    drop(bus);
    assert!(
        weak.upgrade().is_none(),
        "a listener storing its own Subscription/guard must not keep the bus alive"
    );
}
