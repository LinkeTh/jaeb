use std::time::Duration;

use jaeb::EventBus;

#[derive(Debug, PartialEq)]
struct Order(u32);

const WAIT: Duration = Duration::from_secs(5);

fn bus() -> EventBus {
    EventBus::builder().build().expect("build bus")
}

#[tokio::test]
async fn wait_for_returns_recorded_events() {
    let bus = bus();
    let orders = bus.record::<Order>();
    let publisher = tokio::spawn({
        let bus = bus.clone();
        async move {
            bus.publish(Order(1)).await.expect("publish 1");
            bus.publish(Order(2)).await.expect("publish 2");
        }
    });
    let events = orders.wait_for(2, WAIT).await.expect("two events");
    assert_eq!(events.iter().map(|e| e.0).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(orders.last().expect("last").0, 2);
    publisher.await.expect("join");
}

#[tokio::test]
async fn wait_for_times_out() {
    let bus = bus();
    let orders = bus.record::<Order>();
    bus.publish(Order(1)).await.expect("publish");
    let err = orders.wait_for(2, Duration::from_millis(20)).await.expect_err("only one event");
    assert_eq!((err.expected, err.got), (2, 1));
}

#[tokio::test]
async fn clear_forgets_recorded_events() {
    let bus = bus();
    let orders = bus.record::<Order>();
    bus.publish(Order(1)).await.expect("publish 1");
    assert_eq!(orders.len(), 1);
    orders.clear();
    assert!(orders.is_empty());
    bus.publish(Order(2)).await.expect("publish 2");
    assert_eq!(orders.events().iter().map(|e| e.0).collect::<Vec<_>>(), [2]);
}

#[tokio::test]
async fn never_lags() {
    let bus = bus();
    let orders = bus.record::<Order>();
    for i in 0..10_000 {
        bus.publish(Order(i)).await.expect("publish");
    }
    let events = orders.events();
    assert_eq!(events.len(), 10_000);
    assert!(events.iter().enumerate().all(|(i, e)| e.0 as usize == i), "in publish order");
}

#[tokio::test]
async fn recorded_events_stay_readable_after_shutdown() {
    let bus = bus();
    let orders = bus.record::<Order>();
    bus.publish(Order(1)).await.expect("publish");
    bus.shutdown().await.expect("shutdown");
    assert_eq!(orders.events().len(), 1);
    let err = tokio::time::timeout(WAIT, orders.wait_for(2, WAIT))
        .await
        .expect("stopped bus ends the wait early");
    let err = err.expect_err("stopped before two events");
    assert_eq!((err.expected, err.got), (2, 1));
}
