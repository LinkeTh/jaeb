//! Minimal publish/subscribe with one async `EventHandler` and two `SyncEventHandler`s.
//!
//! Sync and async listeners of one event type share a single order per publish:
//! lower `order` runs first (like Spring `@Order`, default 0; ties keep registration order).
//! Sync listeners run inline; async listeners are spawned when their turn comes.

use jaeb::{EventBus, EventHandler, HandlerResult, SubscriptionPolicy, SyncEventHandler};

// ── Events ──────────────────────────────────────────────────────────────

// No `Clone` needed: events are `Arc`-shared (only async closure handlers require `Clone`).
#[derive(Debug)]
struct UserCreated {
    id: u32,
    name: &'static str,
}

// ── Handlers ────────────────────────────────────────────────────────────

struct SendWelcomeEmail;

impl EventHandler<UserCreated> for SendWelcomeEmail {
    async fn handle(&self, event: &UserCreated, _bus: &EventBus) -> HandlerResult {
        println!("async: welcome email to {} (id={})", event.name, event.id);
        Ok(())
    }
}

struct ValidateUser;

impl SyncEventHandler<UserCreated> for ValidateUser {
    fn handle(&self, event: &UserCreated, _bus: &EventBus) -> HandlerResult {
        println!("sync (order -10): validate user {}", event.id);
        Ok(())
    }
}

struct AuditLog;

impl SyncEventHandler<UserCreated> for AuditLog {
    fn handle(&self, event: &UserCreated, _bus: &EventBus) -> HandlerResult {
        println!("sync (order 10): audit user {}", event.id);
        Ok(())
    }
}

// ── Main ────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    let bus = EventBus::builder().build().expect("valid config");

    // Registered out of order on purpose: `order` decides who runs first.
    let _ = bus
        .subscribe_with_policy::<UserCreated, _, _>(AuditLog, SubscriptionPolicy::default().with_order(10))
        .expect("subscribe failed");
    let _ = bus.subscribe::<UserCreated, _, _>(SendWelcomeEmail).expect("subscribe failed"); // default order 0
    let _ = bus
        .subscribe_with_policy::<UserCreated, _, _>(ValidateUser, SubscriptionPolicy::default().with_order(-10))
        .expect("subscribe failed");

    // Returns once the sync listeners are done. The async listener is spawned at its turn (order 0),
    // so its output may appear after the order-10 sync listener.
    bus.publish(UserCreated { id: 1, name: "Alice" }).await.expect("publish failed");

    // `shutdown` waits for in-flight async listeners, so no sleep is needed.
    bus.shutdown().await.expect("shutdown failed");

    println!("done");
}
