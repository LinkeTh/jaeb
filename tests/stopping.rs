use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jaeb::{EventBus, EventBusError, EventHandler, HandlerResult};
use tokio::sync::Notify;

#[derive(Clone, Debug)]
struct Job;

/// Blocks until the bus starts stopping, then records that it checkpointed.
struct Checkpointing {
    started: Arc<Notify>,
    checkpointed: Arc<AtomicBool>,
}

impl EventHandler<Job> for Checkpointing {
    async fn handle(&self, _event: &Job, bus: &EventBus) -> HandlerResult {
        self.started.notify_one();
        tokio::select! {
            () = std::future::pending::<()>() => Ok(()),
            () = bus.stopping() => {
                self.checkpointed.store(true, Ordering::SeqCst);
                Ok(())
            }
        }
    }
}

/// Never finishes on its own; keeps the shutdown drain running until the timeout.
struct Stuck {
    started: Arc<Notify>,
}

impl EventHandler<Job> for Stuck {
    async fn handle(&self, _event: &Job, _bus: &EventBus) -> HandlerResult {
        self.started.notify_one();
        std::future::pending::<()>().await;
        Ok(())
    }
}

#[tokio::test]
async fn handler_waiting_on_stopping_resumes_and_shutdown_completes() {
    let bus = EventBus::builder().shutdown_timeout(Duration::from_secs(5)).build().expect("build bus");
    let started = Arc::new(Notify::new());
    let checkpointed = Arc::new(AtomicBool::new(false));
    let _sub = bus
        .subscribe(Checkpointing {
            started: Arc::clone(&started),
            checkpointed: Arc::clone(&checkpointed),
        })
        .expect("subscribe");

    bus.publish(Job).await.expect("publish");
    started.notified().await;

    tokio::time::timeout(Duration::from_secs(2), bus.shutdown())
        .await
        .expect("shutdown must not wait for the timeout")
        .expect("shutdown succeeds");
    assert!(checkpointed.load(Ordering::SeqCst), "handler should have seen stopping()");
}

#[tokio::test]
async fn stopping_resolves_immediately_on_stopped_bus() {
    let bus = EventBus::builder().build().expect("build bus");
    bus.shutdown().await.expect("shutdown");
    tokio::time::timeout(Duration::from_secs(1), bus.stopping())
        .await
        .expect("stopping() resolves at once on a stopped bus");
}

#[tokio::test]
async fn stopping_is_pending_while_running() {
    let bus = EventBus::builder().build().expect("build bus");
    assert!(
        tokio::time::timeout(Duration::from_millis(50), bus.stopping()).await.is_err(),
        "stopping() must not resolve while the bus runs"
    );
}

#[tokio::test]
async fn stopping_resolves_when_last_bus_handle_is_dropped() {
    let bus = EventBus::builder().build().expect("build bus");
    let stopping = bus.stopping();
    drop(bus);
    tokio::time::timeout(Duration::from_secs(1), stopping)
        .await
        .expect("stopping() resolves once the bus is dropped");
}

#[tokio::test(start_paused = true)]
async fn shutdown_deadline_reports_drain_deadline() {
    let timeout = Duration::from_secs(1);
    let bus = EventBus::builder().shutdown_timeout(timeout).build().expect("build bus");
    let started = Arc::new(Notify::new());
    let _sub = bus
        .subscribe(Stuck {
            started: Arc::clone(&started),
        })
        .expect("subscribe");
    assert_eq!(bus.shutdown_deadline(), None, "no deadline while running");

    bus.publish(Job).await.expect("publish");
    started.notified().await;

    let before = tokio::time::Instant::now();
    let shutdown = tokio::spawn({
        let bus = bus.clone();
        async move { bus.shutdown().await }
    });
    bus.stopping().await;
    let deadline = bus.shutdown_deadline().expect("deadline during drain");
    assert!(deadline >= before + timeout && deadline <= tokio::time::Instant::now() + timeout);

    let result = shutdown.await.expect("shutdown task");
    assert!(matches!(result, Err(EventBusError::ShutdownTimeout)), "got {result:?}");
    assert_eq!(bus.shutdown_deadline(), Some(deadline), "deadline stays after the drain");
}

#[tokio::test]
async fn shutdown_deadline_is_none_when_unbounded() {
    let bus = EventBus::builder().shutdown_timeout_unbounded().build().expect("build bus");
    bus.shutdown().await.expect("shutdown");
    assert_eq!(bus.shutdown_deadline(), None);
}

#[tokio::test(start_paused = true)]
async fn second_shutdown_keeps_the_reported_deadline() {
    let timeout = Duration::from_secs(10);
    let bus = EventBus::builder().shutdown_timeout(timeout).build().expect("build bus");
    let started = Arc::new(Notify::new());
    let _sub = bus
        .subscribe(Stuck {
            started: Arc::clone(&started),
        })
        .expect("subscribe");
    bus.publish(Job).await.expect("publish");
    started.notified().await;

    // The first shutdown is cancelled well before its deadline.
    assert!(tokio::time::timeout(Duration::from_secs(3), bus.shutdown()).await.is_err());
    let deadline = bus.shutdown_deadline().expect("deadline set by the first shutdown");

    let result = bus.shutdown().await;
    assert!(matches!(result, Err(EventBusError::ShutdownTimeout)), "got {result:?}");
    let now = tokio::time::Instant::now();
    assert!(
        now >= deadline && now < deadline + Duration::from_secs(1),
        "second shutdown must abort at the reported deadline, ended {:?} after it",
        now - deadline
    );
}
