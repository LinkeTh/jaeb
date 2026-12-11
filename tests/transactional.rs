//! Tests for `EventBus::transactional` / `TransactionalEvents`.

use std::sync::{Arc, Mutex};

use jaeb::{EventBus, EventBusError, MiddlewareDecision, TransactionalEvents, middleware_fn, sync_handler_fn};

struct Created(u32);
struct Paid(u32);

type Log = Arc<Mutex<Vec<String>>>;

fn bus_with_log() -> (EventBus, Log) {
    let bus = EventBus::builder().build().expect("build bus");
    let log: Log = Arc::default();
    let l = log.clone();
    bus.subscribe(sync_handler_fn::<Created, _>(move |e, _| {
        l.lock().expect("lock").push(format!("created {}", e.0));
        Ok(())
    }))
    .expect("subscribe Created");
    let l = log.clone();
    bus.subscribe(sync_handler_fn::<Paid, _>(move |e, _| {
        if e.0 == 0 {
            return Err("paid 0 rejected".into());
        }
        l.lock().expect("lock").push(format!("paid {}", e.0));
        Ok(())
    }))
    .expect("subscribe Paid");
    (bus, log)
}

fn entries(log: &Log) -> Vec<String> {
    log.lock().expect("lock").clone()
}

#[tokio::test]
async fn nothing_dispatched_before_commit_then_order_preserved() {
    let (bus, log) = bus_with_log();
    let mut events = bus.transactional();
    events.publish(Created(1)).expect("buffer");
    events.publish(Paid(1)).expect("buffer");
    events.publish(Created(2)).expect("buffer");
    assert_eq!(events.len(), 3);
    assert!(entries(&log).is_empty(), "nothing may be dispatched before commit");

    events.commit().await.expect("commit");
    assert_eq!(entries(&log), ["created 1", "paid 1", "created 2"]);
}

#[tokio::test]
async fn rollback_and_drop_discard() {
    let (bus, log) = bus_with_log();
    let mut events = bus.transactional();
    events.publish(Created(1)).expect("buffer");
    events.rollback();

    let mut events = bus.transactional();
    events.publish(Created(2)).expect("buffer");
    drop(events);

    bus.publish(Paid(9)).await.expect("publish");
    assert_eq!(entries(&log), ["paid 9"]);
}

#[tokio::test]
async fn empty_commit_is_ok() {
    let (bus, _log) = bus_with_log();
    let events = bus.transactional();
    assert!(events.is_empty());
    events.commit().await.expect("empty commit");
}

#[tokio::test]
async fn reference_event_rejected_eagerly() {
    let (bus, _log) = bus_with_log();
    let mut events = bus.transactional();
    let err = events.publish::<&Created>(&Created(1)).expect_err("reference event type");
    assert!(matches!(err, EventBusError::UnsupportedEventType { .. }), "got {err:?}");
    assert!(events.is_empty());
}

#[tokio::test]
async fn first_error_returned_and_rest_still_published() {
    let (bus, log) = bus_with_log();
    let mut events = bus.transactional();
    events.publish(Paid(0)).expect("buffer"); // fails
    events.publish(Created(1)).expect("buffer");
    events.publish(Paid(0)).expect("buffer"); // fails again, logged only
    events.publish(Created(2)).expect("buffer");

    let err = events.commit().await.expect_err("first publish fails");
    assert!(matches!(err, EventBusError::HandlerFailed(_)), "got {err:?}");
    assert_eq!(entries(&log), ["created 1", "created 2"]);
}

#[tokio::test]
async fn middleware_applies_at_commit() {
    let (bus, log) = bus_with_log();
    let mut events = bus.transactional();
    events.publish(Created(1)).expect("buffer");
    events.publish(Created(2)).expect("buffer");

    // Added after buffering: commit-time middleware is what counts.
    bus.add_middleware::<Created, _, _>(middleware_fn::<Created, _>(|e| {
        if e.0 == 1 {
            MiddlewareDecision::Reject("no 1".into())
        } else {
            MiddlewareDecision::Continue
        }
    }))
    .expect("add middleware");

    let err = events.commit().await.expect_err("middleware rejects Created(1)");
    assert!(matches!(err, EventBusError::MiddlewareRejected { .. }), "got {err:?}");
    assert_eq!(entries(&log), ["created 2"]);
}

#[tokio::test]
async fn commit_on_stopped_bus_returns_stopped() {
    let (bus, log) = bus_with_log();
    let mut events = bus.transactional();
    events.publish(Created(1)).expect("buffer");
    events.publish(Paid(1)).expect("buffer");
    bus.shutdown().await.expect("shutdown");

    let err = events.commit().await.expect_err("bus stopped");
    assert!(matches!(err, EventBusError::Stopped), "got {err:?}");
    assert!(entries(&log).is_empty());
}

#[test]
fn transactional_events_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TransactionalEvents>();

    fn assert_send<T: Send>(_: &T) {}
    let bus = EventBus::builder().build().expect("build bus");
    assert_send(&bus.transactional().commit());
}
