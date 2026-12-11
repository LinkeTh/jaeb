//! Testing with `bus.record::<E>()` (feature `testing`, enabled here as a dev-dependency only).
//!
//! The application code publishes events; the test builds the bus the same way the app does, records the
//! events it cares about and asserts on them. Run with `cargo test -p testing-recorder`.

use jaeb::{EventBus, EventBusBuilder, EventHandler, HandlerResult};

#[derive(Debug)]
pub struct OrderPlaced {
    pub id: u64,
    pub total_cents: u64,
}

#[derive(Debug)]
pub struct InvoiceIssued {
    pub order_id: u64,
}

/// Issues an invoice for every order, as a follow-up event.
struct Invoicing;

impl EventHandler<OrderPlaced> for Invoicing {
    async fn handle(&self, order: &OrderPlaced, bus: &EventBus) -> HandlerResult {
        bus.publish(InvoiceIssued { order_id: order.id }).await?;
        Ok(())
    }
}

/// The application's wiring, shared by `main` and the tests.
pub fn wiring() -> EventBusBuilder {
    EventBus::builder().middleware::<OrderPlaced, _, _>(|order: &OrderPlaced| {
        if order.total_cents > 0 {
            jaeb::MiddlewareDecision::Continue
        } else {
            jaeb::MiddlewareDecision::Reject("empty order".into())
        }
    })
}

/// Register the application's listeners.
pub fn subscribe_all(bus: &EventBus) -> Result<(), jaeb::EventBusError> {
    bus.subscribe(Invoicing)?;
    Ok(())
}

/// The code under test.
pub async fn place_order(bus: &EventBus, id: u64, total_cents: u64) -> Result<(), jaeb::EventBusError> {
    bus.publish(OrderPlaced { id, total_cents }).await
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn placing_an_order_issues_an_invoice() {
        let bus = wiring().build().expect("build bus");
        subscribe_all(&bus).expect("subscribe");
        // Registered now, before the publish: nothing published from here on is missed.
        let orders = bus.record::<OrderPlaced>();
        let invoices = bus.record::<InvoiceIssued>();

        place_order(&bus, 42, 1_999).await.expect("place order");

        // The invoice is published by an async listener: wait for it (bounded, so a bug fails instead of hanging).
        let issued = invoices.wait_for(1, Duration::from_secs(1)).await.expect("invoice issued");
        assert_eq!(issued[0].order_id, 42);
        assert_eq!(orders.last().expect("order recorded").total_cents, 1_999);

        bus.shutdown().await.expect("shutdown");
        // Recordings stay readable after shutdown.
        assert_eq!(orders.len(), 1);
    }

    #[tokio::test]
    async fn rejected_orders_are_not_recorded() {
        let bus = wiring().build().expect("build bus");
        subscribe_all(&bus).expect("subscribe");
        // Recorders see events after middleware, like listeners do.
        let orders = bus.record::<OrderPlaced>();

        place_order(&bus, 1, 0).await.expect_err("middleware rejects empty orders");

        bus.wait_idle().await;
        assert!(orders.is_empty());
        bus.shutdown().await.expect("shutdown");
    }
}
