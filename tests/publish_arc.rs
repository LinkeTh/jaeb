use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use jaeb::{EventBus, EventBusError, EventHandler, HandlerResult};

/// Deliberately not `Clone`: `publish_arc` must not need it.
#[derive(Debug, PartialEq)]
struct Report(u32);

fn bus() -> EventBus {
    EventBus::builder().build().expect("build bus")
}

fn is_wrapper_error(result: Result<impl std::fmt::Debug, EventBusError>) -> bool {
    matches!(result, Err(EventBusError::UnsupportedEventType { .. }))
}

struct AsyncCounter(Arc<Mutex<Vec<u32>>>);

impl EventHandler<Report> for AsyncCounter {
    async fn handle(&self, event: &Report, _bus: &EventBus) -> HandlerResult {
        self.0.lock().expect("lock seen").push(event.0);
        Ok(())
    }
}

#[tokio::test]
async fn publish_arc_reaches_listeners_of_the_inner_type() {
    let bus = bus();
    let seen: Arc<Mutex<Vec<u32>>> = Arc::default();
    let sink = Arc::clone(&seen);
    let _sync = bus
        .subscribe(move |report: &Report, _: &EventBus| -> HandlerResult {
            sink.lock().expect("lock seen").push(report.0);
            Ok(())
        })
        .expect("subscribe sync");
    let _async = bus.subscribe(AsyncCounter(Arc::clone(&seen))).expect("subscribe async");

    let report = Arc::new(Report(1));
    bus.publish_arc(Arc::clone(&report)).await.expect("publish_arc");
    bus.publish_arc(Arc::new(Report(2))).await.expect("publish_arc");
    bus.wait_idle().await;

    let mut seen = seen.lock().expect("lock seen").clone();
    seen.sort_unstable();
    assert_eq!(seen, [1, 1, 2, 2]);
    assert_eq!(*report, Report(1), "the caller keeps its Arc");
}

#[tokio::test]
async fn publish_arc_without_listener_is_ok() {
    let bus = bus();
    bus.publish_arc(Arc::new(Report(1))).await.expect("no listener is fine");
}

#[tokio::test]
async fn publish_arc_after_shutdown_is_stopped() {
    let bus = bus();
    bus.shutdown().await.expect("shutdown");
    assert!(matches!(bus.publish_arc(Arc::new(Report(1))).await, Err(EventBusError::Stopped)));
}

#[tokio::test]
async fn publish_rejects_wrapper_types() {
    let bus = bus();
    assert!(is_wrapper_error(bus.publish(Arc::new(Report(1))).await));
    assert!(is_wrapper_error(bus.publish(Box::new(Report(1))).await));
    assert!(is_wrapper_error(bus.publish_and_wait(Arc::new(Report(1))).await));
    assert!(is_wrapper_error(bus.publish_detached(Box::new(Report(1)))));
    assert!(is_wrapper_error(bus.publish_arc(Arc::new(Arc::new(Report(1)))).await));
}

#[tokio::test]
#[allow(clippy::borrowed_box)] // `&Box<Report>` is the point: a `Box<Report>` listener.
async fn subscribe_and_middleware_reject_wrapper_types() {
    let bus = bus();
    assert!(is_wrapper_error(
        bus.subscribe(|_: &Arc<Report>, _: &EventBus| -> HandlerResult { Ok(()) })
    ));
    assert!(is_wrapper_error(
        bus.subscribe(|_: &Box<Report>, _: &EventBus| -> HandlerResult { Ok(()) })
    ));
    assert!(is_wrapper_error(
        bus.add_middleware(jaeb::middleware_fn(|_: &Arc<Report>| jaeb::MiddlewareDecision::Continue))
    ));
}

#[tokio::test]
async fn next_rejects_wrapper_types() {
    let bus = bus();
    assert!(is_wrapper_error(bus.next::<Arc<Report>>().await));
}

#[tokio::test]
async fn stream_of_wrapper_type_ends_immediately() {
    let bus = bus();
    assert!(bus.stream::<Box<Report>>().next().await.is_none());
}

#[tokio::test]
async fn transactional_publish_rejects_wrapper_types() {
    let bus = bus();
    let mut tx = bus.transactional();
    assert!(is_wrapper_error(tx.publish(Arc::new(Report(1)))));
}

#[tokio::test]
async fn publish_after_rejects_wrapper_types() {
    let bus = bus();
    assert!(is_wrapper_error(bus.publish_after(Duration::from_millis(1), Arc::new(Report(1)))));
}

#[tokio::test]
async fn wrapper_error_message_points_to_publish_arc() {
    let err = bus().publish(Arc::new(Report(1))).await.expect_err("rejected");
    let msg = err.to_string();
    assert!(msg.contains("publish_arc") && msg.contains("*boxed"), "got {msg}");
}

#[tokio::test]
async fn types_merely_containing_a_wrapper_are_events() {
    let bus = bus();
    bus.publish(vec![Arc::new(Report(1))]).await.expect("Vec<Arc<_>> is a normal event type");
    bus.publish(Some(Box::new(Report(1))))
        .await
        .expect("Option<Box<_>> is a normal event type");
    bus.publish((Arc::new(1u8), 2u32))
        .await
        .expect("a tuple starting with an Arc is a normal event type");
    let f: fn(Box<u8>) = |_| {};
    bus.publish(f).await.expect("a fn pointer taking a Box is a normal event type");
    bus.publish([Arc::new(Report(1)), Arc::new(Report(2))])
        .await
        .expect("an array of Arcs is a normal event type");
}

#[tokio::test]
async fn forwarding_an_any_event_is_rejected() {
    #[derive(Clone)]
    struct Ping;
    let bus = EventBus::builder().build().expect("build bus");
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = std::sync::Mutex::new(Some(tx));
    bus.subscribe_all(move |any: &jaeb::AnyEvent, bus: &EventBus| {
        if any.is::<Ping>()
            && let Some(tx) = tx.lock().expect("lock").take()
        {
            let bus = bus.clone();
            let any = any.clone();
            tokio::spawn(async move {
                let _ = tx.send(bus.publish(any).await);
            });
        }
        Ok(())
    })
    .expect("subscribe_all");
    assert!(
        matches!(bus.next::<jaeb::AnyEvent>().await, Err(EventBusError::UnsupportedEventType { .. })),
        "next::<AnyEvent> is rejected"
    );
    bus.publish(Ping).await.expect("publish");
    let forwarded = rx.await.expect("forward result");
    assert!(matches!(forwarded, Err(EventBusError::UnsupportedEventType { .. })), "got {forwarded:?}");
}
