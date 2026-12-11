//! Introspection: handler `name()`, `BusStats`, `stats()`, and `is_running()`.

use jaeb::{EventBus, EventHandler, HandlerResult, SyncEventHandler};

// ── Events ──────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct EventA;

#[derive(Clone, Debug)]
struct EventB;

// ── Handlers ────────────────────────────────────────────────────────────

struct HandlerA;
impl EventHandler<EventA> for HandlerA {
    async fn handle(&self, _event: &EventA, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
    fn name(&self) -> Option<&'static str> {
        Some("handler-a")
    }
}

struct HandlerB;
impl SyncEventHandler<EventB> for HandlerB {
    fn handle(&self, _event: &EventB, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
    fn name(&self) -> Option<&'static str> {
        Some("handler-b")
    }
}

// ── Main ────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    let bus = EventBus::builder().build().expect("valid config");

    let _ = bus.subscribe::<EventA, _, _>(HandlerA).expect("subscribe failed");
    let _ = bus.subscribe::<EventB, _, _>(HandlerB).expect("subscribe failed");

    // stats() returns a point-in-time snapshot of the bus state.
    let stats = bus.stats();
    println!("total subscriptions: {}", stats.total_subscriptions());
    println!("registered event types: {:?}", stats.subscriptions_by_event.keys().collect::<Vec<_>>());
    println!("dispatches in-flight: {}", stats.dispatches_in_flight);
    println!("in-flight async: {}", stats.in_flight_async);

    // Per-event-type details include listener names.
    for (event_type, listeners) in &stats.subscriptions_by_event {
        for listener in listeners {
            println!("  [{event_type}] {}, name={:?}", listener.subscription_id, listener.name);
        }
    }

    // is_running() checks whether the bus is still running.
    println!("running: {}", bus.is_running());

    bus.shutdown().await.expect("shutdown failed");

    // After shutdown, is_running returns false; stats still shows the final state.
    println!("running after shutdown: {}", bus.is_running());
    let final_stats = bus.stats();
    println!("subscriptions after shutdown: {}", final_stats.total_subscriptions());

    println!("done");
}
