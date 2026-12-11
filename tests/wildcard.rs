use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jaeb::{AnyEvent, Conditional, DeadLetter, EventBus, EventBusError, HandlerResult, MiddlewareDecision, SubscriptionPolicy, middleware_fn};

#[derive(Clone, Debug, PartialEq)]
struct Order(u32);

#[derive(Clone, Debug, PartialEq)]
struct Ping;

type Log = Arc<Mutex<Vec<String>>>;

fn bus() -> EventBus {
    EventBus::builder().build().expect("build bus")
}

fn entries(log: &Log) -> Vec<String> {
    log.lock().expect("lock log").clone()
}

/// A sync wildcard listener that records `tag:<event name>` for every event it sees.
fn wildcard(log: &Log, tag: &'static str) -> impl Fn(&AnyEvent, &EventBus) -> HandlerResult + Send + Sync + 'static {
    let log = Arc::clone(log);
    move |event: &AnyEvent, _: &EventBus| {
        log.lock().expect("lock log").push(format!("{tag}:{}", event.name()));
        Ok(())
    }
}

/// A sync `Order` listener that records `tag`.
fn typed(log: &Log, tag: &'static str) -> impl Fn(&Order, &EventBus) -> HandlerResult + Send + Sync + 'static {
    let log = Arc::clone(log);
    move |_: &Order, _: &EventBus| {
        log.lock().expect("lock log").push(tag.to_owned());
        Ok(())
    }
}

fn order_name() -> &'static str {
    std::any::type_name::<Order>()
}

#[tokio::test]
async fn receives_every_type_including_types_without_typed_listener() {
    let bus = bus();
    let log: Log = Arc::default();
    let _all = bus.subscribe_all(wildcard(&log, "all")).expect("subscribe_all");
    let _typed = bus.subscribe(typed(&log, "typed")).expect("subscribe");

    bus.publish(Order(1)).await.expect("publish order");
    bus.publish(Ping).await.expect("publish ping (no typed listener)");

    assert_eq!(
        entries(&log),
        [
            format!("all:{}", order_name()),
            "typed".to_owned(),
            format!("all:{}", std::any::type_name::<Ping>())
        ]
    );
}

#[tokio::test]
async fn any_event_accessors() {
    let bus = bus();
    let seen: Arc<Mutex<Option<AnyEvent>>> = Arc::default();
    let sink = Arc::clone(&seen);
    let _all = bus
        .subscribe_all(move |event: &AnyEvent, _: &EventBus| -> HandlerResult {
            *sink.lock().expect("lock seen") = Some(event.clone());
            Ok(())
        })
        .expect("subscribe_all");

    bus.publish(Order(7)).await.expect("publish");

    let event = seen.lock().expect("lock seen").take().expect("wildcard saw the event");
    assert_eq!(event.name(), order_name());
    assert!(event.is::<Order>());
    assert!(!event.is::<Ping>());
    assert_eq!(event.downcast_ref::<Order>(), Some(&Order(7)));
    assert_eq!(event.event_type_id(), std::any::TypeId::of::<Order>());
    assert!(event.as_any().is::<Order>());
    assert!(format!("{event:?}").contains("Order"), "debug shows the name: {event:?}");
}

#[tokio::test]
async fn never_receives_dead_letters() {
    let bus = bus();
    let log: Log = Arc::default();
    let _all = bus.subscribe_all(wildcard(&log, "all")).expect("subscribe_all");
    let _failing = bus
        .subscribe_with_policy(
            |_: Order, _: EventBus| async { Err::<(), _>("boom".into()) },
            SubscriptionPolicy::default().with_dead_letter(true),
        )
        .expect("subscribe");
    let letters: Arc<Mutex<Vec<DeadLetter>>> = Arc::default();
    let sink = Arc::clone(&letters);
    let _dl = bus
        .subscribe_dead_letters(move |dl: &DeadLetter, _: &EventBus| -> HandlerResult {
            sink.lock().expect("lock letters").push(dl.clone());
            Ok(())
        })
        .expect("subscribe dead letters");

    let _ = bus.publish_and_wait(Order(1)).await;
    let letter = letters.lock().expect("lock letters").first().cloned().expect("dead letter delivered");
    // A directly published DeadLetter does not reach wildcards either.
    bus.publish(letter).await.expect("republish dead letter");

    assert_eq!(letters.lock().expect("lock letters").len(), 2);
    assert_eq!(entries(&log), [format!("all:{}", order_name())]);
}

#[tokio::test]
async fn dead_letter_without_dead_letter_listener_skips_wildcards() {
    let bus = bus();
    let log: Log = Arc::default();
    let _all = bus.subscribe_all(wildcard(&log, "all")).expect("subscribe_all");
    let _failing = bus
        .subscribe_with_policy(
            |_: Order, _: EventBus| async { Err::<(), _>("boom".into()) },
            SubscriptionPolicy::default().with_dead_letter(true),
        )
        .expect("subscribe");

    let _ = bus.publish_and_wait(Order(1)).await;

    assert_eq!(entries(&log), [format!("all:{}", order_name())]);
}

#[tokio::test]
async fn interleaves_with_typed_listeners_by_order() {
    let bus = bus();
    let log: Log = Arc::default();
    let at = |order| SubscriptionPolicy::default().with_order(order);
    let _w2 = bus
        .subscribe_with_policy::<AnyEvent, _, _>(wildcard(&log, "w2"), at(2))
        .expect("subscribe_all");
    let _b = bus.subscribe_with_policy(typed(&log, "b"), at(1)).expect("subscribe");
    // Equal order: registration order, so this wildcard runs before `b2`.
    let _w1 = bus
        .subscribe_with_policy::<AnyEvent, _, _>(wildcard(&log, "w1"), at(1))
        .expect("subscribe_all");
    let _b2 = bus.subscribe_with_policy(typed(&log, "b2"), at(1)).expect("subscribe");
    let _a = bus.subscribe_with_policy(typed(&log, "a"), at(-1)).expect("subscribe");

    bus.publish(Order(1)).await.expect("publish");

    let name = order_name();
    assert_eq!(
        entries(&log),
        [
            "a".to_owned(),
            "b".to_owned(),
            format!("w1:{name}"),
            "b2".to_owned(),
            format!("w2:{name}")
        ]
    );
}

#[tokio::test]
async fn sync_failure_stops_later_listeners_and_returns_handler_failed() {
    let bus = bus();
    let log: Log = Arc::default();
    let failing = bus
        .subscribe_with_policy::<AnyEvent, _, _>(
            |_: &AnyEvent, _: &EventBus| -> HandlerResult { Err("wildcard boom".into()) },
            SubscriptionPolicy::default().with_name("auditor"),
        )
        .expect("subscribe_all");
    let _later = bus
        .subscribe_with_policy(typed(&log, "later"), SubscriptionPolicy::default().with_order(1))
        .expect("subscribe");

    let err = bus.publish(Order(1)).await.expect_err("sync wildcard failure fails the publish");

    match err {
        EventBusError::HandlerFailed(failure) => {
            assert_eq!(failure.event_name, order_name());
            assert_eq!(failure.subscription_id, failing.id());
            assert_eq!(failure.handler_name, Some("auditor"));
        }
        other => panic!("expected HandlerFailed, got {other:?}"),
    }
    assert!(entries(&log).is_empty(), "later listener skipped");
}

#[tokio::test]
async fn async_failure_dead_letters_the_original_event() {
    let bus = bus();
    let _failing = bus
        .subscribe_with_policy::<AnyEvent, _, _>(
            |_: AnyEvent, _: EventBus| async { Err::<(), _>("async wildcard boom".into()) },
            SubscriptionPolicy::default().with_dead_letter(true).with_max_retries(1),
        )
        .expect("subscribe_all");
    let letters: Arc<Mutex<Vec<DeadLetter>>> = Arc::default();
    let sink = Arc::clone(&letters);
    let _dl = bus
        .subscribe_dead_letters(move |dl: &DeadLetter, _: &EventBus| -> HandlerResult {
            sink.lock().expect("lock letters").push(dl.clone());
            Ok(())
        })
        .expect("subscribe dead letters");

    let err = bus.publish_and_wait(Order(3)).await.expect_err("async wildcard fails");
    assert!(
        matches!(err, EventBusError::AsyncHandlersFailed { ref failures, .. } if failures.len() == 1),
        "got {err:?}"
    );

    let letters = letters.lock().expect("lock letters");
    assert_eq!(letters.len(), 1);
    assert_eq!(letters[0].event.name(), order_name());
    assert_eq!(
        letters[0].event.downcast_ref::<Order>(),
        Some(&Order(3)),
        "the original event, not an AnyEvent"
    );
    assert_eq!(letters[0].attempts, 2);
}

#[tokio::test]
async fn condition_receives_any_event() {
    let bus = bus();
    let log: Log = Arc::default();
    let _orders_only = bus
        .subscribe_all(Conditional::new(wildcard(&log, "all"), |event: &AnyEvent| event.is::<Order>()))
        .expect("subscribe_all");

    bus.publish(Ping).await.expect("publish ping");
    bus.publish(Order(1)).await.expect("publish order");

    assert_eq!(entries(&log), [format!("all:{}", order_name())]);
}

#[tokio::test]
async fn unsubscribe_and_guard_remove_the_wildcard() {
    let bus = bus();
    let log: Log = Arc::default();
    let sub = bus.subscribe_all(wildcard(&log, "sub")).expect("subscribe_all");
    let guard = bus.subscribe_all(wildcard(&log, "guard")).expect("subscribe_all").into_guard();
    let _typed = bus.subscribe(typed(&log, "typed")).expect("subscribe");

    assert!(sub.unsubscribe().expect("unsubscribe"), "removed");
    drop(guard);
    bus.publish(Order(1)).await.expect("publish order");
    bus.publish(Ping).await.expect("publish ping");

    assert_eq!(entries(&log), ["typed"]);
    assert!(bus.stats().wildcard_subscriptions.is_empty());
}

#[tokio::test]
async fn stats_list_wildcards_once() {
    let bus = bus();
    let log: Log = Arc::default();
    let all = bus
        .subscribe_with_policy::<AnyEvent, _, _>(wildcard(&log, "all"), SubscriptionPolicy::default().with_name("audit"))
        .expect("subscribe_all");
    let _typed = bus.subscribe(typed(&log, "typed")).expect("subscribe");

    let stats = bus.stats();
    assert_eq!(stats.total_subscriptions(), 2);
    assert_eq!(stats.wildcard_subscriptions.len(), 1);
    assert_eq!(stats.wildcard_subscriptions[0].subscription_id, all.id());
    assert_eq!(stats.wildcard_subscriptions[0].name, Some("audit"));
    assert!(!stats.wildcard_subscriptions[0].is_async);
    assert_eq!(stats.listeners_for::<Order>().len(), 1, "wildcards not repeated per type");
    assert_eq!(stats.subscriptions_by_event.keys().copied().collect::<Vec<_>>(), [order_name()]);
}

#[tokio::test]
async fn publish_and_wait_waits_for_async_wildcards() {
    let bus = bus();
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let _all = bus
        .subscribe_all(move |_: AnyEvent, _: EventBus| {
            let flag = Arc::clone(&flag);
            async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                flag.store(true, Ordering::SeqCst);
                Ok(())
            }
        })
        .expect("subscribe_all");

    bus.publish_and_wait(Ping).await.expect("publish_and_wait");

    assert!(done.load(Ordering::SeqCst), "async wildcard finished before publish_and_wait returned");
}

#[tokio::test]
async fn middleware_rejection_keeps_the_event_from_wildcards() {
    let bus = bus();
    let log: Log = Arc::default();
    let _all = bus.subscribe_all(wildcard(&log, "all")).expect("subscribe_all");
    bus.add_middleware(middleware_fn(|order: &Order| {
        if order.0 == 0 {
            MiddlewareDecision::Reject("zero".into())
        } else {
            MiddlewareDecision::Continue
        }
    }))
    .expect("add middleware");

    let err = bus.publish(Order(0)).await.expect_err("rejected");
    assert!(matches!(err, EventBusError::MiddlewareRejected { .. }), "got {err:?}");
    bus.publish(Order(1)).await.expect("accepted");

    assert_eq!(entries(&log), [format!("all:{}", order_name())]);
}

#[tokio::test]
async fn subscribe_with_any_event_registers_a_wildcard() {
    let bus = bus();
    let log: Log = Arc::default();
    let _plain = bus.subscribe::<AnyEvent, _, _>(wildcard(&log, "plain")).expect("subscribe AnyEvent");
    bus.publish(Order(1)).await.expect("publish");
    bus.publish(7_u32).await.expect("publish");

    assert_eq!(entries(&log), [format!("plain:{}", order_name()), "plain:u32".to_owned()]);
    let stats = bus.stats();
    assert_eq!(stats.wildcard_subscriptions.len(), 1);
    assert!(stats.subscriptions_by_event.is_empty(), "not registered as an `AnyEvent` type slot");
    bus.add_middleware(middleware_fn::<AnyEvent, _>(|_| MiddlewareDecision::Continue))
        .expect("middleware of AnyEvent is global");
    assert_eq!(bus.stats().global_middlewares, 1);
}

#[tokio::test]
async fn handler_descriptor_can_register_a_wildcard() {
    struct Audit(Log);

    impl jaeb::HandlerDescriptor for Audit {
        fn register(&self, bus: &EventBus, _deps: &jaeb::Deps) -> Result<jaeb::Subscription, EventBusError> {
            bus.subscribe_with_policy::<AnyEvent, _, _>(wildcard(&self.0, "audit"), SubscriptionPolicy::default().with_name("audit"))
        }
    }

    let log: Log = Arc::default();
    let bus = EventBus::builder().handler(Audit(Arc::clone(&log))).build().expect("build bus");
    bus.publish(Order(1)).await.expect("publish");

    assert_eq!(entries(&log), [format!("audit:{}", order_name())]);
    assert_eq!(bus.stats().wildcard_subscriptions[0].name, Some("audit"));
}
