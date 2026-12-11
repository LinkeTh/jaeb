//! Minimal publish/subscribe with one async `EventHandler`, two `SyncEventHandler`s and two closures.
//!
//! Sync and async listeners of one event type share a single order per publish:
//! lower `order` runs first (like Spring `@Order`, default 0; ties keep registration order).
//! Sync listeners run inline; async listeners are spawned when their turn comes.
//!
//! Closures work too: a sync closure takes `&E`, an async closure takes `E` by value (a clone, so it needs `E: Clone`).

use jaeb::{EventBus, EventHandler, HandlerResult, SubscriptionPolicy, SyncEventHandler};

// ── Events ──────────────────────────────────────────────────────────────

// Events are `Arc`-shared; `Clone` is only needed for the async closure below.
#[derive(Clone, Debug)]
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
    // `subscribe_with_policy` takes the whole policy: start from `SubscriptionPolicy::default()`.
    bus.subscribe_with_policy::<UserCreated, _, _>(AuditLog, SubscriptionPolicy::default().with_order(10))
        .expect("subscribe failed");
    bus.subscribe::<UserCreated, _, _>(SendWelcomeEmail).expect("subscribe failed"); // default order 0
    bus.subscribe_with_policy::<UserCreated, _, _>(ValidateUser, SubscriptionPolicy::default().with_order(-10))
        .expect("subscribe failed");

    // Closures (default order 0): sync takes `&UserCreated`, async takes a `UserCreated` clone.
    bus.subscribe(|event: &UserCreated, _bus: &EventBus| -> HandlerResult {
        println!("sync closure: user {}", event.id);
        Ok(())
    })
    .expect("subscribe sync closure failed");
    bus.subscribe(|event: UserCreated, _bus: EventBus| async move {
        println!("async closure: user {}", event.name);
        Ok(())
    })
    .expect("subscribe async closure failed");

    // Returns once the sync listeners are done. The async listener is spawned at its turn (order 0),
    // so its output may appear after the order-10 sync listener.
    bus.publish(UserCreated { id: 1, name: "Alice" }).await.expect("publish failed");

    // `shutdown` waits for in-flight async listeners, so no sleep is needed.
    bus.shutdown().await.expect("shutdown failed");

    println!("done");
}
