use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{FutureExt, StreamExt};
use jaeb::{DeadLetter, EventBus, EventBusError, HandlerResult, Lagged, MiddlewareDecision, SubscriptionPolicy, middleware_fn};

#[derive(Debug, PartialEq)]
struct Order(u32);

#[derive(Clone)]
struct Ping;

const WAIT: Duration = Duration::from_secs(5);

fn bus() -> EventBus {
    EventBus::builder().build().expect("build bus")
}

async fn next_order(stream: &mut jaeb::EventStream<Order>) -> u32 {
    let item = tokio::time::timeout(WAIT, stream.next()).await.expect("timed out").expect("stream ended");
    item.expect("lagged").0
}

#[tokio::test]
async fn receives_events_in_publish_order() {
    let bus = bus();
    let mut stream = bus.stream::<Order>();
    for i in 0..5 {
        bus.publish(Order(i)).await.expect("publish");
    }
    for i in 0..5 {
        assert_eq!(next_order(&mut stream).await, i);
    }
}

#[tokio::test]
async fn every_stream_gets_every_event() {
    let bus = bus();
    let mut first = bus.stream::<Order>();
    let mut second = bus.stream::<Order>();
    bus.publish(Order(1)).await.expect("publish 1");
    bus.publish(Order(2)).await.expect("publish 2");
    for stream in [&mut first, &mut second] {
        assert_eq!(next_order(stream).await, 1);
        assert_eq!(next_order(stream).await, 2);
    }
}

#[tokio::test]
async fn middleware_rejected_event_is_not_seen() {
    let bus = bus();
    bus.add_middleware(middleware_fn(|order: &Order| {
        if order.0 == 0 {
            MiddlewareDecision::Reject("zero".into())
        } else {
            MiddlewareDecision::Continue
        }
    }))
    .expect("middleware");
    let mut stream = bus.stream::<Order>();
    let rejected = bus.publish(Order(0)).await;
    assert!(matches!(rejected, Err(EventBusError::MiddlewareRejected { .. })), "got {rejected:?}");
    bus.publish(Order(1)).await.expect("publish");
    assert_eq!(next_order(&mut stream).await, 1);
}

#[tokio::test]
async fn sees_the_event_before_listeners_run() {
    let bus = bus();
    let stream = Arc::new(Mutex::new(bus.stream::<Order>()));
    let in_listener = Arc::clone(&stream);
    bus.subscribe_with_policy(
        move |order: &Order, _: &EventBus| -> HandlerResult {
            let mut stream = in_listener.lock().expect("lock stream");
            let seen = stream.next().now_or_never().expect("event already in the stream").expect("stream ended");
            assert_eq!(seen.expect("lagged").0, order.0);
            Ok(())
        },
        SubscriptionPolicy::default().with_order(i32::MIN),
    )
    .expect("subscribe");
    bus.publish(Order(7)).await.expect("listener saw the event in the stream");
}

#[tokio::test]
async fn full_buffer_reports_lag_then_remaining_events() {
    let bus = bus();
    let mut stream = bus.stream_with_capacity::<Order>(2);
    for i in 0..5 {
        bus.publish(Order(i)).await.expect("publish");
    }
    let lagged = tokio::time::timeout(WAIT, stream.next()).await.expect("timed out").expect("stream ended");
    let Err(Lagged { missed, .. }) = lagged else {
        panic!("expected lag, got {lagged:?}")
    };
    assert_eq!(missed, 3);
    assert_eq!(next_order(&mut stream).await, 3);
    assert_eq!(next_order(&mut stream).await, 4);
}

#[tokio::test]
async fn ends_on_shutdown_after_buffered_events() {
    let bus = bus();
    let mut stream = bus.stream::<Order>();
    bus.publish(Order(1)).await.expect("publish");
    bus.shutdown().await.expect("shutdown");
    assert_eq!(next_order(&mut stream).await, 1, "buffered event still delivered");
    assert!(tokio::time::timeout(WAIT, stream.next()).await.expect("timed out").is_none());
}

#[tokio::test]
async fn pending_stream_ends_on_shutdown() {
    let bus = bus();
    let mut stream = bus.stream::<Order>();
    let waiting = tokio::spawn(async move { stream.next().await.is_none() });
    tokio::task::yield_now().await;
    bus.shutdown().await.expect("shutdown");
    assert!(
        tokio::time::timeout(WAIT, waiting).await.expect("timed out").expect("join"),
        "stream ended"
    );
}

#[tokio::test]
async fn ends_when_every_bus_handle_is_dropped() {
    let bus = bus();
    let mut stream = bus.stream::<Order>();
    drop(bus);
    assert!(tokio::time::timeout(WAIT, stream.next()).await.expect("timed out").is_none());
}

#[tokio::test]
async fn stream_on_stopped_bus_ends_immediately() {
    let bus = bus();
    bus.shutdown().await.expect("shutdown");
    assert!(bus.stream::<Order>().next().await.is_none());
}

#[tokio::test]
async fn reference_event_type_ends_immediately() {
    let bus = bus();
    assert!(bus.stream::<&'static Order>().next().await.is_none());
}

#[tokio::test]
async fn sees_dead_letters() {
    let bus = bus();
    bus.subscribe_with_policy(
        |_: Ping, _: EventBus| async { Err::<(), _>("async boom".into()) },
        SubscriptionPolicy::default().with_dead_letter(true),
    )
    .expect("subscribe");
    let mut stream = bus.stream::<DeadLetter>();
    bus.publish(Ping).await.expect("publish");
    let dead_letter = tokio::time::timeout(WAIT, stream.next()).await.expect("timed out").expect("stream ended");
    assert_eq!(dead_letter.expect("lagged").event.name(), std::any::type_name::<Ping>());
}

#[tokio::test]
async fn stream_is_not_a_listener() {
    let bus = bus();
    let before = format!("{:?}", bus.stats());
    let stream = bus.stream::<Order>();
    assert_eq!(format!("{:?}", bus.stats()), before);
    drop(stream);
}

#[test]
fn stream_is_send_unpin_debug() {
    fn assert_traits<T: Send + Unpin + std::fmt::Debug>() {}
    assert_traits::<jaeb::EventStream<Order>>();
}
