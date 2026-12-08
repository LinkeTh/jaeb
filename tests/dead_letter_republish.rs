use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jaeb::{DeadLetter, EventBus, EventHandler, HandlerResult, SyncEventHandler};
use tokio::sync::mpsc;

struct Job;

struct FailingJob;

impl EventHandler<Job> for FailingJob {
    async fn handle(&self, _event: &Job, _bus: &EventBus) -> HandlerResult {
        Err("job failed".into())
    }
}

/// Forwards every dead letter it sees and re-publishes the first one once.
struct Republisher {
    republished: AtomicBool,
    tx: mpsc::UnboundedSender<DeadLetter>,
}

impl SyncEventHandler<DeadLetter> for Republisher {
    fn handle(&self, event: &DeadLetter, bus: &EventBus) -> HandlerResult {
        self.tx.send(event.clone()).expect("dead letter receiver alive");
        if !self.republished.swap(true, Ordering::SeqCst) {
            bus.publish_detached(event.clone())?;
        }
        Ok(())
    }
}

#[tokio::test]
async fn publishing_a_dead_letter_reaches_dead_letter_listeners() {
    let bus = EventBus::builder().build().expect("valid config");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let _dl = bus
        .subscribe_dead_letters(Republisher {
            republished: AtomicBool::new(false),
            tx,
        })
        .expect("subscribe dead letters");
    let _job = bus.subscribe(FailingJob).expect("subscribe job");

    bus.publish(Job).await.expect("publish");

    let first = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("timed out waiting for dead letter")
        .expect("dead letter channel closed");
    let second = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("re-published dead letter never reached the listener")
        .expect("dead letter channel closed");
    assert_eq!(first.subscription_id, second.subscription_id);
    assert!(Arc::ptr_eq(&first.error, &second.error), "the re-published dead letter is the same one");

    bus.shutdown().await.expect("shutdown");
    assert!(rx.try_recv().is_err(), "a re-published dead letter must not loop");
}
