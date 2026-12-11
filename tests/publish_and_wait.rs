//! `publish_and_wait`: dispatch like `publish`, then wait for exactly the async listener tasks this publish spawned.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jaeb::{
    AnyEvent, Conditional, DeadLetter, EventBus, EventBusError, HandlerResult, Middleware, MiddlewareDecision, RetryStrategy, SubscriptionPolicy,
};
use tokio::sync::{Notify, oneshot};

#[derive(Clone)]
struct Job;

#[derive(Clone)]
struct FollowUp;

#[derive(Clone)]
struct Probe;

const WAIT: Duration = Duration::from_secs(5);

fn retrying(max_retries: usize) -> SubscriptionPolicy {
    SubscriptionPolicy::new()
        .with_max_retries(max_retries)
        .with_retry_strategy(RetryStrategy::Fixed(Duration::from_millis(1)))
}

#[tokio::test]
async fn waits_for_slow_async_listeners_under_backpressure() {
    // One permit: the second listener's spawn waits for the first to finish, and the wait covers both.
    let bus = EventBus::builder().max_concurrent_async(1).build().expect("build bus");
    let done = Arc::new(AtomicUsize::new(0));
    for _ in 0..2 {
        let done = Arc::clone(&done);
        bus.subscribe(move |_: Job, _: EventBus| {
            let done = Arc::clone(&done);
            async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                done.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .expect("subscribe slow listener");
    }

    tokio::time::timeout(WAIT, bus.publish_and_wait(Job))
        .await
        .expect("publish_and_wait finishes")
        .expect("all listeners succeed");
    assert_eq!(done.load(Ordering::SeqCst), 2, "both listeners finished before publish_and_wait returned");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn reports_failures_in_dispatch_order_after_retries_and_dead_letters() {
    let bus = EventBus::builder().build().expect("build bus");
    let letters = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&letters);
    bus.subscribe_dead_letters(move |_: &DeadLetter, _: &EventBus| -> HandlerResult {
        seen.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
    .expect("subscribe dead letters");

    // The slow failure is dispatched first, so it is first in `failures` although it finishes last.
    let slow = bus
        .subscribe_with_policy(
            |_: Job, _: EventBus| async {
                tokio::time::sleep(Duration::from_millis(30)).await;
                Err("slow failure".into())
            },
            retrying(2).with_order(0).with_name("slow"),
        )
        .expect("subscribe slow failing listener");
    bus.subscribe_with_policy(|_: Job, _: EventBus| async { Ok(()) }, SubscriptionPolicy::new().with_order(1))
        .expect("subscribe succeeding listener");
    let fast = bus
        .subscribe_with_policy(
            |_: Job, _: EventBus| async { Err("fast failure".into()) },
            SubscriptionPolicy::new().with_order(2),
        )
        .expect("subscribe fast failing listener");

    let err = tokio::time::timeout(WAIT, bus.publish_and_wait(Job))
        .await
        .expect("publish_and_wait finishes")
        .expect_err("two listeners fail");
    let EventBusError::AsyncHandlersFailed { event_name, failures, .. } = &err else {
        panic!("expected AsyncHandlersFailed, got {err:?}");
    };
    assert!(event_name.ends_with("Job"), "event name: {event_name}");
    assert_eq!(failures.len(), 2);
    assert_eq!(failures[0].subscription_id, slow.id());
    assert_eq!(failures[0].handler_name, Some("slow"));
    assert_eq!(failures[0].attempts, 3, "1 attempt + 2 retries");
    assert_eq!(failures[0].error.to_string(), "slow failure");
    assert_eq!(failures[1].subscription_id, fast.id());
    assert_eq!(failures[1].attempts, 1);
    assert_eq!(std::error::Error::source(&err).map(ToString::to_string).as_deref(), Some("slow failure"));
    assert_eq!(
        letters.load(Ordering::SeqCst),
        2,
        "dead letters were delivered before publish_and_wait returned"
    );
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn does_not_wait_for_other_publishes() {
    let bus = EventBus::builder().build().expect("build bus");
    let gate = Arc::new(Notify::new());
    let blocking = Arc::new(AtomicBool::new(true));
    let (gate_in, block_first) = (Arc::clone(&gate), Arc::clone(&blocking));
    bus.subscribe(move |_: Job, _: EventBus| {
        let gate = Arc::clone(&gate_in);
        // Only the first (plain) publish blocks.
        let block = block_first.swap(false, Ordering::SeqCst);
        async move {
            if block {
                gate.notified().await;
            }
            Ok(())
        }
    })
    .expect("subscribe listener");

    bus.publish(Job).await.expect("plain publish");
    tokio::time::timeout(WAIT, bus.publish_and_wait(Job))
        .await
        .expect("not blocked by the other publish's task")
        .expect("own listener succeeds");
    gate.notify_one();
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn does_not_wait_for_follow_up_publishes() {
    let bus = EventBus::builder().build().expect("build bus");
    let gate = Arc::new(Notify::new());
    let gate_in = Arc::clone(&gate);
    bus.subscribe(move |_: FollowUp, _: EventBus| {
        let gate = Arc::clone(&gate_in);
        async move {
            gate.notified().await;
            Ok(())
        }
    })
    .expect("subscribe follow-up listener");
    bus.subscribe(|_: Job, bus: EventBus| async move {
        bus.publish(FollowUp).await?;
        Ok(())
    })
    .expect("subscribe job listener");

    tokio::time::timeout(WAIT, bus.publish_and_wait(Job))
        .await
        .expect("follow-up listener is not awaited")
        .expect("job listener succeeds");
    gate.notify_one();
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn skipped_and_dropped_listeners_are_not_failures() {
    let bus = EventBus::builder().build().expect("build bus");
    bus.subscribe(Conditional::new(
        |_: Job, _: EventBus| async { Err("would fail".into()) },
        |_: &Job| false,
    ))
    .expect("subscribe skipped listener");
    let gate = Arc::new(Notify::new());
    let gate_in = Arc::clone(&gate);
    bus.subscribe_with_policy(
        move |_: Job, _: EventBus| {
            let gate = Arc::clone(&gate_in);
            async move {
                gate.notified().await;
                Err("fails once released".into())
            }
        },
        SubscriptionPolicy::new()
            .with_max_concurrent(1)
            .with_when_full(jaeb::WhenFull::Drop)
            .with_dead_letter(false),
    )
    .expect("subscribe limited listener");

    // Fills the limited listener's only slot, so the next publish drops it.
    bus.publish(Job).await.expect("plain publish");
    tokio::time::timeout(WAIT, bus.publish_and_wait(Job))
        .await
        .expect("publish_and_wait finishes")
        .expect("skipped and dropped listeners are not failures");
    gate.notify_one();
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn sync_failure_waits_for_spawned_listeners_then_returns_handler_failed() {
    let bus = EventBus::builder().build().expect("build bus");
    let early_done = Arc::new(AtomicBool::new(false));
    let later_ran = Arc::new(AtomicBool::new(false));
    let early = Arc::clone(&early_done);
    bus.subscribe_with_policy(
        move |_: Job, _: EventBus| {
            let early = Arc::clone(&early);
            async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                early.store(true, Ordering::SeqCst);
                Ok(())
            }
        },
        SubscriptionPolicy::new().with_order(0),
    )
    .expect("subscribe early async listener");
    bus.subscribe_with_policy(
        |_: &Job, _: &EventBus| -> HandlerResult { Err("sync failure".into()) },
        SubscriptionPolicy::new().with_order(1),
    )
    .expect("subscribe failing sync listener");
    let later = Arc::clone(&later_ran);
    bus.subscribe_with_policy(
        move |_: Job, _: EventBus| {
            later.store(true, Ordering::SeqCst);
            async { Ok(()) }
        },
        SubscriptionPolicy::new().with_order(2),
    )
    .expect("subscribe later async listener");

    let err = tokio::time::timeout(WAIT, bus.publish_and_wait(Job))
        .await
        .expect("publish_and_wait finishes")
        .expect_err("sync listener fails");
    assert!(matches!(err, EventBusError::HandlerFailed(_)), "got {err:?}");
    assert!(
        early_done.load(Ordering::SeqCst),
        "the async listener spawned before the failure was awaited"
    );
    assert!(!later_ran.load(Ordering::SeqCst), "listeners after the failure are skipped");
    bus.shutdown().await.expect("shutdown");
}

/// Subscribe a `Job` listener that runs `publish_and_wait(FollowUp)` and reports the result.
fn nested_wait_reporter(bus: &EventBus) -> oneshot::Receiver<Result<(), EventBusError>> {
    let (tx, rx) = oneshot::channel();
    let tx = Arc::new(Mutex::new(Some(tx)));
    bus.subscribe(move |_: Job, bus: EventBus| {
        let tx = Arc::clone(&tx);
        async move {
            let result = bus.publish_and_wait(FollowUp).await;
            if let Some(tx) = tx.lock().expect("lock").take() {
                tx.send(result).ok();
            }
            Ok(())
        }
    })
    .expect("subscribe nested waiter");
    rx
}

#[tokio::test]
async fn nested_in_async_handler_with_limit_is_rejected() {
    let bus = EventBus::builder().max_concurrent_async(1).build().expect("build bus");
    let follow_ups = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&follow_ups);
    bus.subscribe(move |_: FollowUp, _: EventBus| {
        counter.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }
    })
    .expect("subscribe follow-up listener");
    let rx = nested_wait_reporter(&bus);

    bus.publish(Job).await.expect("publish job");
    let result = tokio::time::timeout(WAIT, rx).await.expect("no deadlock").expect("handler reported");
    assert!(matches!(result, Err(EventBusError::WouldDeadlock)), "got {result:?}");
    bus.shutdown().await.expect("shutdown");
    assert_eq!(follow_ups.load(Ordering::SeqCst), 0, "a rejected publish_and_wait dispatches nothing");
}

/// The handler's marker survives a publish it awaits, so async middleware of that nested publish is caught too.
struct WaitingMiddleware {
    bus: EventBus,
    result: Arc<Mutex<Option<Result<(), EventBusError>>>>,
}

impl Middleware<Probe> for WaitingMiddleware {
    async fn process(&self, _event: &Probe) -> MiddlewareDecision {
        let result = self.bus.publish_and_wait(FollowUp).await;
        *self.result.lock().expect("lock") = Some(result);
        MiddlewareDecision::Continue
    }
}

#[tokio::test]
async fn nested_in_middleware_of_a_publish_awaited_by_an_async_handler_is_rejected() {
    let bus = EventBus::builder().max_concurrent_async(1).build().expect("build bus");
    let result = Arc::new(Mutex::new(None));
    bus.add_middleware::<Probe, _, _>(WaitingMiddleware {
        bus: bus.clone(),
        result: Arc::clone(&result),
    })
    .expect("add middleware");
    let done = Arc::new(Notify::new());
    let signal = Arc::clone(&done);
    bus.subscribe(move |_: Job, bus: EventBus| {
        let signal = Arc::clone(&signal);
        async move {
            bus.publish(Probe).await?;
            signal.notify_one();
            Ok(())
        }
    })
    .expect("subscribe job listener");

    bus.publish(Job).await.expect("publish job");
    tokio::time::timeout(WAIT, done.notified()).await.expect("no deadlock");
    let nested = result.lock().expect("lock").take().expect("middleware ran");
    assert!(matches!(nested, Err(EventBusError::WouldDeadlock)), "got {nested:?}");
    // Outside a handler the same middleware may wait.
    bus.publish(Probe).await.expect("publish probe directly");
    let direct = result.lock().expect("lock").take().expect("middleware ran");
    assert!(direct.is_ok(), "got {direct:?}");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn nested_in_async_handler_without_limit_waits() {
    let bus = EventBus::builder().build().expect("build bus");
    let follow_up_done = Arc::new(AtomicBool::new(false));
    let done = Arc::clone(&follow_up_done);
    bus.subscribe(move |_: FollowUp, _: EventBus| {
        let done = Arc::clone(&done);
        async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            done.store(true, Ordering::SeqCst);
            Ok(())
        }
    })
    .expect("subscribe follow-up listener");
    let rx = nested_wait_reporter(&bus);

    bus.publish(Job).await.expect("publish job");
    let result = tokio::time::timeout(WAIT, rx).await.expect("handler finishes").expect("handler reported");
    assert!(result.is_ok(), "got {result:?}");
    assert!(follow_up_done.load(Ordering::SeqCst), "the nested wait covered the follow-up listener");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn shutdown_timeout_abort_ends_the_wait() {
    let bus = EventBus::builder()
        .shutdown_timeout(Duration::from_millis(20))
        .build()
        .expect("build bus");
    let started = Arc::new(Notify::new());
    let signal = Arc::clone(&started);
    bus.subscribe(move |_: Job, _: EventBus| {
        signal.notify_one();
        std::future::pending::<HandlerResult>()
    })
    .expect("subscribe hanging listener");

    let waiter = tokio::spawn({
        let bus = bus.clone();
        async move { bus.publish_and_wait(Job).await }
    });
    tokio::time::timeout(WAIT, started.notified()).await.expect("listener started");
    assert!(matches!(bus.shutdown().await, Err(EventBusError::ShutdownTimeout)));
    let result = tokio::time::timeout(WAIT, waiter).await.expect("the wait ends").expect("join");
    assert!(matches!(result, Err(EventBusError::ShutdownTimeout)), "got {result:?}");
}

#[tokio::test]
async fn dropping_the_future_leaves_the_listeners_running() {
    let bus = EventBus::builder().build().expect("build bus");
    let gate = Arc::new(Notify::new());
    let finished = Arc::new(Notify::new());
    let (gate_in, signal) = (Arc::clone(&gate), Arc::clone(&finished));
    bus.subscribe(move |_: Job, _: EventBus| {
        let (gate, signal) = (Arc::clone(&gate_in), Arc::clone(&signal));
        async move {
            gate.notified().await;
            signal.notify_one();
            Ok(())
        }
    })
    .expect("subscribe gated listener");

    assert!(
        tokio::time::timeout(Duration::from_millis(20), bus.publish_and_wait(Job)).await.is_err(),
        "still waiting for the gated listener"
    );
    gate.notify_one();
    tokio::time::timeout(WAIT, finished.notified())
        .await
        .expect("the listener keeps running after the wait was dropped");
    bus.shutdown().await.expect("shutdown");
}

fn one_slot() -> SubscriptionPolicy {
    SubscriptionPolicy::new().with_max_concurrent(1)
}

fn is_wait_inside(result: &Result<(), EventBusError>) -> bool {
    matches!(result, Err(EventBusError::WouldDeadlock))
}

/// Reports the result of the handler's `publish_and_wait` instead of returning it, so the outer wait sees no failure.
type Reported = Arc<Mutex<Option<Result<(), EventBusError>>>>;

fn take(reported: &Reported) -> Result<(), EventBusError> {
    reported.lock().expect("lock").take().expect("nested publish_and_wait ran")
}

#[tokio::test]
async fn waiting_on_own_type_at_its_slot_limit_is_rejected() {
    let bus = EventBus::builder().build().expect("build bus");
    let reported: Reported = Arc::default();
    let sink = Arc::clone(&reported);
    bus.subscribe_with_policy(
        move |job: u32, bus: EventBus| {
            let sink = Arc::clone(&sink);
            async move {
                if job == 0 {
                    *sink.lock().expect("lock") = Some(bus.publish_and_wait(1u32).await);
                }
                Ok(())
            }
        },
        one_slot(),
    )
    .expect("subscribe");

    tokio::time::timeout(WAIT, bus.publish_and_wait(0u32))
        .await
        .expect("no deadlock")
        .expect("outer wait");
    let nested = take(&reported);
    assert!(is_wait_inside(&nested), "got {nested:?}");
    // A plain publish from the same place only defers the slot wait.
    bus.publish(1u32).await.expect("plain publish");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn dead_letter_listener_waiting_on_the_failed_listeners_slot_is_rejected() {
    let bus = EventBus::builder().build().expect("build bus");
    bus.subscribe_with_policy(
        |job: u32, _: EventBus| async move { if job == 0 { Err("fail".into()) } else { Ok(()) } },
        one_slot(),
    )
    .expect("subscribe failing listener");
    let reported: Reported = Arc::default();
    let sink = Arc::clone(&reported);
    bus.subscribe_dead_letters(move |_: DeadLetter, bus: EventBus| {
        let sink = Arc::clone(&sink);
        async move {
            // Runs in the failed listener's task, which still holds its slot.
            *sink.lock().expect("lock") = Some(bus.publish_and_wait(1u32).await);
            Ok(())
        }
    })
    .expect("subscribe dead letters");

    let outer = tokio::time::timeout(WAIT, bus.publish_and_wait(0u32)).await.expect("no deadlock");
    assert!(matches!(outer, Err(EventBusError::AsyncHandlersFailed { .. })), "got {outer:?}");
    let nested = take(&reported);
    assert!(is_wait_inside(&nested), "got {nested:?}");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn wildcard_listener_waiting_on_another_type_is_rejected() {
    let bus = EventBus::builder().build().expect("build bus");
    let reported: Reported = Arc::default();
    let sink = Arc::clone(&reported);
    bus.subscribe_with_policy::<AnyEvent, _, _>(
        move |event: jaeb::AnyEvent, bus: EventBus| {
            let sink = Arc::clone(&sink);
            async move {
                // One slot shared by every event type: handling `Job` holds the one `Probe` needs.
                if event.is::<Job>() {
                    *sink.lock().expect("lock") = Some(bus.publish_and_wait(Probe).await);
                }
                Ok(())
            }
        },
        one_slot(),
    )
    .expect("subscribe wildcard");

    tokio::time::timeout(WAIT, bus.publish_and_wait(Job))
        .await
        .expect("no deadlock")
        .expect("outer wait");
    let nested = take(&reported);
    assert!(is_wait_inside(&nested), "got {nested:?}");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn waiting_chain_back_to_a_held_slot_is_rejected() {
    let bus = EventBus::builder().build().expect("build bus");
    // L1 (slot S1) waits on FollowUp; L2 (slot S2) waits on Job, which needs S1 held by its waiting caller.
    bus.subscribe_with_policy(
        |_: Job, bus: EventBus| async move {
            bus.publish_and_wait(FollowUp).await?;
            Ok(())
        },
        one_slot(),
    )
    .expect("subscribe L1");
    let reported: Reported = Arc::default();
    let sink = Arc::clone(&reported);
    bus.subscribe_with_policy(
        move |_: FollowUp, bus: EventBus| {
            let sink = Arc::clone(&sink);
            async move {
                *sink.lock().expect("lock") = Some(bus.publish_and_wait(Job).await);
                Ok(())
            }
        },
        one_slot(),
    )
    .expect("subscribe L2");

    tokio::time::timeout(WAIT, bus.publish_and_wait(Job))
        .await
        .expect("no deadlock")
        .expect("outer wait");
    let nested = take(&reported);
    assert!(is_wait_inside(&nested), "got {nested:?}");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn plain_publish_parent_passes_on_no_slots() {
    let bus = EventBus::builder().build().expect("build bus");
    // L1 only publishes (does not wait), so its slot frees and L2's wait on Job may succeed.
    let (tx, rx) = oneshot::channel();
    let tx = Arc::new(Mutex::new(Some(tx)));
    bus.subscribe_with_policy(
        |n: u32, bus: EventBus| async move {
            if n == 0 {
                bus.publish(FollowUp).await?;
            }
            Ok(())
        },
        one_slot(),
    )
    .expect("subscribe L1");
    bus.subscribe_with_policy(
        move |_: FollowUp, bus: EventBus| {
            let tx = Arc::clone(&tx);
            async move {
                let result = bus.publish_and_wait(1u32).await;
                if let Some(tx) = tx.lock().expect("lock").take() {
                    tx.send(result).ok();
                }
                Ok(())
            }
        },
        one_slot(),
    )
    .expect("subscribe L2");

    bus.publish(0u32).await.expect("publish");
    let result = tokio::time::timeout(WAIT, rx).await.expect("no deadlock").expect("reported");
    assert!(result.is_ok(), "got {result:?}");
    bus.shutdown().await.expect("shutdown");
}
