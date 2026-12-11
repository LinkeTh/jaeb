//! Graceful shutdown: drain in-flight tasks, abort on timeout.
//!
//! `shutdown()` waits for async handlers to complete. When a
//! `shutdown_timeout` is configured, remaining tasks are aborted at
//! the deadline and `ShutdownTimeout` is returned.
//!
//! Long-running handlers can stop early instead of being aborted: race the work against
//! `bus.stopping()` (resolves once shutdown starts) and check `bus.shutdown_deadline()` for the time left.

use std::time::Duration;

use jaeb::{EventBus, EventBusError, EventHandler, HandlerResult};

// ── Events ──────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct QuickJob;

#[derive(Clone, Debug)]
struct SlowJob;

#[derive(Clone, Debug)]
struct Import {
    rows: u32,
}

// ── Handlers ────────────────────────────────────────────────────────────

struct QuickHandler;
impl EventHandler<QuickJob> for QuickHandler {
    async fn handle(&self, _event: &QuickJob, _bus: &EventBus) -> HandlerResult {
        tokio::time::sleep(Duration::from_millis(50)).await;
        println!("quick job completed");
        Ok(())
    }
}

struct VerySlowHandler;
impl EventHandler<SlowJob> for VerySlowHandler {
    async fn handle(&self, _event: &SlowJob, _bus: &EventBus) -> HandlerResult {
        tokio::time::sleep(Duration::from_secs(5)).await;
        println!("slow job completed");
        Ok(())
    }
}

/// Imports rows one by one; on shutdown it saves a checkpoint and returns instead of being aborted.
struct Importer;
impl EventHandler<Import> for Importer {
    async fn handle(&self, event: &Import, bus: &EventBus) -> HandlerResult {
        let stopping = bus.stopping(); // cancel-safe; does not keep the bus alive
        tokio::pin!(stopping);
        for row in 1..=event.rows {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
                () = &mut stopping => {
                    let left = bus
                        .shutdown_deadline()
                        .map(|deadline| deadline.saturating_duration_since(tokio::time::Instant::now()));
                    println!("scenario C: stopping at row {row}, checkpoint saved ({left:?} left before abort)");
                    return Ok(());
                }
            }
        }
        println!("import completed");
        Ok(())
    }
}

// ── Main ────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    // Scenario A: handlers finish before the timeout — clean drain.
    {
        let bus = EventBus::builder()
            .shutdown_timeout(Duration::from_secs(2))
            .build()
            .expect("valid config");

        let _ = bus.subscribe::<QuickJob, _, _>(QuickHandler).expect("subscribe failed");
        bus.publish(QuickJob).await.expect("publish failed");

        match bus.shutdown().await {
            Ok(()) => println!("scenario A: drained cleanly"),
            Err(e) => println!("scenario A: unexpected error: {e}"),
        }
    }

    // Scenario B: handler exceeds timeout — bus returns ShutdownTimeout.
    {
        let bus = EventBus::builder()
            .shutdown_timeout(Duration::from_millis(200))
            .build()
            .expect("valid config");

        let _ = bus.subscribe::<SlowJob, _, _>(VerySlowHandler).expect("subscribe failed");
        bus.publish(SlowJob).await.expect("publish failed");

        match bus.shutdown().await {
            Err(EventBusError::ShutdownTimeout) => println!("scenario B: timed out (expected)"),
            other => println!("scenario B: unexpected result: {other:?}"),
        }
    }

    // Scenario C: the handler sees `stopping()` and finishes early — clean drain, no abort.
    {
        let bus = EventBus::builder()
            .shutdown_timeout(Duration::from_secs(2))
            .build()
            .expect("valid config");

        let _ = bus.subscribe::<Import, _, _>(Importer).expect("subscribe failed");
        bus.publish(Import { rows: 1_000 }).await.expect("publish failed");
        tokio::time::sleep(Duration::from_millis(250)).await; // let a few rows through

        match bus.shutdown().await {
            Ok(()) => println!("scenario C: drained cleanly"),
            Err(e) => println!("scenario C: unexpected error: {e}"),
        }
    }

    // After shutdown, further publishes return Stopped.
    let bus = EventBus::builder().build().expect("valid config");
    bus.shutdown().await.expect("shutdown failed");
    match bus.publish(QuickJob).await {
        Err(EventBusError::Stopped) => println!("post-shutdown publish: Stopped (expected)"),
        other => println!("unexpected: {other:?}"),
    }
}
