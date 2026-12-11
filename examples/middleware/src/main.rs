//! Middleware: global and typed pre-dispatch filtering.
//!
//! Global middleware (a middleware for `AnyEvent`) sees every published event (not the dead letters the bus delivers).
//! Typed middleware (for one event type `E`) only runs for its target event type. Rejection short-circuits the pipeline.
//!
//! The optional `after` hook runs once the dispatch has ended (listeners done or stopped), in reverse
//! registration order, on every middleware that let the event through: a place for timing and outcome logging.

use jaeb::{AnyEvent, EventBus, EventBusError, HandlerResult, MiddlewareDecision, PublishOutcome, SyncEventHandler, SyncMiddleware};

// ── Events ──────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Order {
    id: u32,
    vip: bool,
}

#[derive(Clone, Debug)]
struct Metric {
    name: &'static str,
}

// ── Middleware ───────────────────────────────────────────────────────────

/// Global: logs every event that passes through the bus.
struct LogAllMiddleware;

impl SyncMiddleware<AnyEvent> for LogAllMiddleware {
    fn process(&self, event: &AnyEvent) -> MiddlewareDecision {
        println!("[middleware] global: saw event {}", event.name());
        MiddlewareDecision::Continue
    }

    /// Runs after the dispatch, also when a later middleware rejected the event. Async listener
    /// results are not included (`async_spawned` counts the tasks); use `publish_and_wait` for those.
    fn after(&self, event: &AnyEvent, outcome: &PublishOutcome<'_>) {
        let result = match outcome.result {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("err: {err}"),
        };
        println!(
            "[middleware] after {}: {result} (async spawned: {}, took {:?})",
            event.name(),
            outcome.async_spawned,
            outcome.elapsed
        );
    }
}

/// Typed: rejects non-VIP orders.
struct VipOnlyMiddleware;

impl SyncMiddleware<Order> for VipOnlyMiddleware {
    fn process(&self, event: &Order) -> MiddlewareDecision {
        if event.vip {
            MiddlewareDecision::Continue
        } else {
            MiddlewareDecision::Reject(format!("order {} is not VIP", event.id))
        }
    }
}

// ── Handlers ────────────────────────────────────────────────────────────

struct OrderHandler;
impl SyncEventHandler<Order> for OrderHandler {
    fn handle(&self, event: &Order, _bus: &EventBus) -> HandlerResult {
        println!("handler: processing order {}", event.id);
        Ok(())
    }
}

struct MetricHandler;
impl SyncEventHandler<Metric> for MetricHandler {
    fn handle(&self, event: &Metric, _bus: &EventBus) -> HandlerResult {
        println!("handler: recorded metric {}", event.name);
        Ok(())
    }
}

// ── Main ────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    let bus = EventBus::builder().build().expect("valid config");

    let _ = bus.add_middleware(LogAllMiddleware).expect("add global middleware failed");
    let _ = bus.add_middleware(VipOnlyMiddleware).expect("add typed middleware failed");

    let _ = bus.subscribe::<Order, _, _>(OrderHandler).expect("subscribe failed");
    let _ = bus.subscribe::<Metric, _, _>(MetricHandler).expect("subscribe failed");

    // VIP order: passes both middlewares.
    bus.publish(Order { id: 1, vip: true }).await.expect("publish failed");

    // Non-VIP order: rejected by typed middleware.
    match bus.publish(Order { id: 2, vip: false }).await {
        Err(EventBusError::MiddlewareRejected { event_name, reason, .. }) => {
            println!("rejected {event_name}: {reason}");
        }
        other => panic!("expected MiddlewareRejected, got {other:?}"),
    }

    // Metric event: only global middleware runs (typed middleware is scoped to Order).
    bus.publish(Metric { name: "cpu_usage" }).await.expect("publish failed");

    bus.shutdown().await.expect("shutdown failed");
}
