use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jaeb::{EventBus, EventHandler, HandlerResult};

#[derive(Clone, Debug)]
struct Ping;

#[derive(Clone, Debug)]
struct Pong;

// Publishes Pong from inside the async handle method.
struct PingHandler;

impl EventHandler<Ping> for PingHandler {
    async fn handle(&self, _event: &Ping, bus: &EventBus) -> HandlerResult {
        bus.publish(Pong).await.map_err(|e| e.to_string())?;
        Ok(())
    }
}

struct PongHandler {
    count: Arc<AtomicUsize>,
    notify: Arc<tokio::sync::Notify>,
}

impl EventHandler<Pong> for PongHandler {
    async fn handle(&self, _event: &Pong, _bus: &EventBus) -> HandlerResult {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.notify.notify_one();
        Ok(())
    }
}

#[tokio::test]
async fn async_handler_can_publish_to_bus() {
    let bus = EventBus::builder().build().expect("valid config");
    let pong_count = Arc::new(AtomicUsize::new(0));
    let notified = Arc::new(tokio::sync::Notify::new());

    let _ = bus.subscribe(PingHandler).expect("subscribe ping");
    let _ = bus
        .subscribe(PongHandler {
            count: Arc::clone(&pong_count),
            notify: Arc::clone(&notified),
        })
        .expect("subscribe pong");

    bus.publish(Ping).await.expect("publish ping");

    // Wait for PongHandler to fire before shutting down.
    tokio::time::timeout(std::time::Duration::from_secs(2), notified.notified())
        .await
        .expect("PongHandler did not fire within 2s");

    bus.shutdown().await.expect("shutdown");

    assert_eq!(pong_count.load(Ordering::SeqCst), 1, "pong handler should have fired once");
}

#[tokio::test]
async fn async_closure_handler_can_publish_to_bus() {
    let bus = EventBus::builder().build().expect("valid config");
    let pong_count = Arc::new(AtomicUsize::new(0));
    let notified = Arc::new(tokio::sync::Notify::new());

    let pong_count_clone = Arc::clone(&pong_count);
    let notify_clone = Arc::clone(&notified);
    let _ = bus
        .subscribe(move |_event: Pong, _bus: EventBus| {
            let count = Arc::clone(&pong_count_clone);
            let notify = Arc::clone(&notify_clone);
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                notify.notify_one();
                Ok(())
            }
        })
        .expect("subscribe pong closure");

    let _ = bus
        .subscribe(|_event: Ping, bus: EventBus| async move {
            bus.publish(Pong).await.map_err(|e: jaeb::EventBusError| e.to_string())?;
            Ok(())
        })
        .expect("subscribe ping closure");

    bus.publish(Ping).await.expect("publish ping");

    // Wait for the pong closure handler to fire before shutting down.
    tokio::time::timeout(std::time::Duration::from_secs(2), notified.notified())
        .await
        .expect("pong closure handler did not fire within 2s");

    bus.shutdown().await.expect("shutdown");

    assert_eq!(pong_count.load(Ordering::SeqCst), 1, "pong closure handler should have fired once");
}

#[cfg(feature = "macros")]
mod macro_tests {
    #![allow(deprecated)] // `#[handler]` is deprecated; still tested until removed.

    use super::*;
    use jaeb::handler;

    #[handler]
    async fn on_ping(_event: &Ping, bus: &EventBus) -> HandlerResult {
        bus.publish(Pong).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    #[tokio::test]
    async fn macro_handler_can_use_bus() {
        let bus = EventBus::builder().handler(OnPingHandler).build().expect("valid config");

        let pong_count = Arc::new(AtomicUsize::new(0));
        let notified = Arc::new(tokio::sync::Notify::new());

        let _ = bus
            .subscribe(PongHandler {
                count: Arc::clone(&pong_count),
                notify: Arc::clone(&notified),
            })
            .expect("subscribe pong");

        bus.publish(Ping).await.expect("publish ping");

        // Wait for PongHandler to fire before shutting down.
        tokio::time::timeout(std::time::Duration::from_secs(2), notified.notified())
            .await
            .expect("PongHandler did not fire within 2s");

        bus.shutdown().await.expect("shutdown");

        assert_eq!(
            pong_count.load(Ordering::SeqCst),
            1,
            "pong handler should have fired once via #[handler] macro"
        );
    }
}

#[derive(Clone)]
struct Job;

/// An async handler of bus A publishing to bus B holds none of B's permits, so B's backpressure applies.
#[tokio::test(start_paused = true)]
async fn publish_from_other_bus_handler_respects_backpressure() {
    let bus_b = EventBus::builder().max_concurrent_async(1).build().expect("valid config");
    let _slow = bus_b
        .subscribe::<Job, _, _>(|_: Job, _: EventBus| async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            HandlerResult::Ok(())
        })
        .expect("subscribe B");

    let bus_a = EventBus::builder().build().expect("valid config");
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = Arc::new(std::sync::Mutex::new(Some(tx)));
    let _forward = bus_a
        .subscribe::<Ping, _, _>(move |_: Ping, _: EventBus| {
            let bus_b = bus_b.clone();
            let tx = Arc::clone(&tx);
            async move {
                let started = tokio::time::Instant::now();
                for _ in 0..3 {
                    bus_b.publish(Job).await.map_err(|e| e.to_string())?;
                }
                let max_in_flight = bus_b.stats().in_flight_async;
                if let Some(tx) = tx.lock().expect("lock").take() {
                    let _ = tx.send((started.elapsed(), max_in_flight));
                }
                HandlerResult::Ok(())
            }
        })
        .expect("subscribe A");

    bus_a.publish(Ping).await.expect("publish");
    let (elapsed, in_flight) = rx.await.expect("forwarder reports");
    assert!(
        elapsed >= std::time::Duration::from_millis(200),
        "the third publish must wait for B's permit, took {elapsed:?}"
    );
    assert!(in_flight <= 1, "B must not have more than one async task in flight, had {in_flight}");
}
