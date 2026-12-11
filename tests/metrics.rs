#![cfg(feature = "metrics")]

use std::any::type_name;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jaeb::{DeadLetter, EventBus, EventHandler, HandlerResult, SubscriptionPolicy, SyncEventHandler};
use metrics_util::debugging::{DebugValue, DebuggingRecorder};

type SnapshotEntries = Vec<(
    metrics_util::CompositeKey,
    Option<metrics::Unit>,
    Option<metrics::SharedString>,
    DebugValue,
)>;

#[derive(Clone, Debug)]
struct MetricEvent;

#[derive(Clone, Debug)]
struct RetryMetricEvent;

#[derive(Clone, Debug)]
struct DeadLetterMetricEvent;

struct DeadLetterCounter {
    count: Arc<AtomicUsize>,
}

impl SyncEventHandler<DeadLetter> for DeadLetterCounter {
    fn handle(&self, _event: &DeadLetter, _bus: &EventBus) -> HandlerResult {
        self.count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn labels_match(key: &metrics::Key, required: &[(&str, &str)]) -> bool {
    required
        .iter()
        .all(|(required_key, required_value)| key.labels().any(|label| label.key() == *required_key && label.value() == *required_value))
}

fn counter_value(entries: &SnapshotEntries, metric_name: &str, required_labels: &[(&str, &str)]) -> u64 {
    entries
        .iter()
        .filter_map(|(key, _unit, _desc, value)| {
            if key.key().name() != metric_name || !labels_match(key.key(), required_labels) {
                return None;
            }

            match value {
                DebugValue::Counter(v) => Some(*v),
                _ => None,
            }
        })
        .sum()
}

fn histogram_samples(entries: &SnapshotEntries, metric_name: &str, required_labels: &[(&str, &str)]) -> usize {
    entries
        .iter()
        .filter_map(|(key, _unit, _desc, value)| {
            if key.key().name() != metric_name || !labels_match(key.key(), required_labels) {
                return None;
            }

            match value {
                DebugValue::Histogram(values) => Some(values.len()),
                _ => None,
            }
        })
        .sum()
}

#[tokio::test(flavor = "current_thread")]
async fn publish_increments_event_counter() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let _sub = bus
        .subscribe::<MetricEvent, _, _>(|_event: &MetricEvent, _bus: &EventBus| Ok(()))
        .expect("subscribe");

    for _ in 0..3 {
        bus.publish(MetricEvent).await.expect("publish");
    }
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let value = counter_value(&snapshot, "eventbus.publish", &[("event", type_name::<MetricEvent>())]);
    assert_eq!(value, 3);
}

#[tokio::test(flavor = "current_thread")]
async fn listener_dispatch_records_histogram_values() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let _sub = bus
        .subscribe::<MetricEvent, _, _>(|_event: &MetricEvent, _bus: &EventBus| Ok(()))
        .expect("subscribe");

    for _ in 0..4 {
        bus.publish(MetricEvent).await.expect("publish");
    }
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let samples = histogram_samples(&snapshot, "eventbus.handler.duration_seconds", &[("event", type_name::<MetricEvent>())]);
    assert_eq!(samples, 4);
    let (_, unit, desc, _) = snapshot
        .iter()
        .find(|(key, ..)| key.key().name() == "eventbus.handler.duration_seconds")
        .expect("duration histogram");
    assert_eq!(*unit, Some(metrics::Unit::Seconds), "described with a unit");
    assert!(desc.is_some(), "described with help text");
}

#[tokio::test(flavor = "current_thread")]
async fn dropped_event_increments_dropped_counter() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let release = Arc::new(tokio::sync::Notify::new());
    let bus = EventBus::builder().build().expect("valid config");
    let gate = Arc::clone(&release);
    let policy = SubscriptionPolicy::default()
        .with_max_concurrent(1)
        .with_when_full(jaeb::WhenFull::Drop)
        .with_name("slow");
    let _sub = bus
        .subscribe_with_policy(
            move |_event: MetricEvent, _bus: EventBus| {
                let gate = Arc::clone(&gate);
                async move {
                    gate.notified().await;
                    Ok(())
                }
            },
            policy,
        )
        .expect("subscribe");

    for _ in 0..3 {
        bus.publish(MetricEvent).await.expect("publish");
    }
    release.notify_one();
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let labels = [("event", type_name::<MetricEvent>()), ("handler", "slow")];
    assert_eq!(counter_value(&snapshot, "eventbus.handler.dropped", &labels), 2);
}

#[derive(Clone, Debug)]
struct SizedEvent(u64);

#[tokio::test(flavor = "current_thread")]
async fn skipped_event_is_neither_dropped_nor_an_invocation() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let release = Arc::new(tokio::sync::Notify::new());
    let bus = EventBus::builder().build().expect("valid config");
    let gate = Arc::clone(&release);
    let handler = move |_event: SizedEvent, _bus: EventBus| {
        let gate = Arc::clone(&gate);
        async move {
            gate.notified().await;
            Ok(())
        }
    };
    let policy = SubscriptionPolicy::default().with_max_concurrent(1).with_name("big-only");
    let _sub = bus
        .subscribe_with_policy(jaeb::Conditional::new(handler, |e: &SizedEvent| e.0 >= 100), policy)
        .expect("subscribe");

    // The big event fills the only slot; the small ones arrive while it is full but are skipped, not dropped.
    bus.publish(SizedEvent(100)).await.expect("publish big");
    for _ in 0..3 {
        bus.publish(SizedEvent(1)).await.expect("publish small");
    }
    release.notify_one();
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let labels = [("event", type_name::<SizedEvent>()), ("handler", "big-only")];
    assert_eq!(counter_value(&snapshot, "eventbus.handler.dropped", &labels), 0);
    assert_eq!(histogram_samples(&snapshot, "eventbus.handler.duration_seconds", &labels), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn retry_metrics_error_counter_tracks_terminal_failure() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let policy = SubscriptionPolicy::default().with_max_retries(2).with_dead_letter(false);

    let _sub = bus
        .subscribe_with_policy::<RetryMetricEvent, _, _>(
            |_event: RetryMetricEvent, _bus: EventBus| async move { Err::<(), _>("always fail".into()) },
            policy,
        )
        .expect("subscribe");

    bus.publish(RetryMetricEvent).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let value = counter_value(&snapshot, "eventbus.handler.error", &[("event", type_name::<RetryMetricEvent>())]);
    assert_eq!(value, 1);
    // Every handler metric uses the `handler` key; an unnamed listener gets the constant `unnamed`.
    let labelled = counter_value(
        &snapshot,
        "eventbus.handler.error",
        &[("event", type_name::<RetryMetricEvent>()), ("handler", "unnamed")],
    );
    assert_eq!(labelled, 1, "unnamed listener must get handler=\"unnamed\"");
    let samples = histogram_samples(
        &snapshot,
        "eventbus.handler.duration_seconds",
        &[("event", type_name::<RetryMetricEvent>()), ("handler", "unnamed")],
    );
    assert_eq!(samples, 3, "every attempt is timed with the same handler label");
}

#[tokio::test(flavor = "current_thread")]
async fn dead_letter_publication_is_counted() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let dead_letter_hits = Arc::new(AtomicUsize::new(0));

    let _dl = bus
        .subscribe_dead_letters(DeadLetterCounter {
            count: Arc::clone(&dead_letter_hits),
        })
        .expect("subscribe dead letters");

    let _sub = bus
        .subscribe::<DeadLetterMetricEvent, _, _>(|_event: DeadLetterMetricEvent, _bus: EventBus| async move { Err::<(), _>("boom".into()) })
        .expect("subscribe failing handler");

    bus.publish(DeadLetterMetricEvent).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(dead_letter_hits.load(Ordering::SeqCst), 1);

    let snapshot = snapshotter.snapshot().into_vec();
    let value = counter_value(&snapshot, "eventbus.publish", &[("event", type_name::<DeadLetter>())]);
    assert_eq!(value, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn dead_letter_counter_fires_on_creation() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let _sub = bus
        .subscribe::<DeadLetterMetricEvent, _, _>(|_event: DeadLetterMetricEvent, _bus: EventBus| async move { Err::<(), _>("boom".into()) })
        .expect("subscribe failing handler");

    bus.publish(DeadLetterMetricEvent).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let value = counter_value(&snapshot, "eventbus.dead_letter", &[("event", type_name::<DeadLetterMetricEvent>())]);
    assert_eq!(value, 1, "dead letter counter must fire exactly once");
}

#[tokio::test(flavor = "current_thread")]
async fn dead_letter_counter_does_not_fire_when_disabled() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let policy = SubscriptionPolicy::default().with_dead_letter(false);
    let _sub = bus
        .subscribe_with_policy::<DeadLetterMetricEvent, _, _>(
            |_event: DeadLetterMetricEvent, _bus: EventBus| async move { Err::<(), _>("boom".into()) },
            policy,
        )
        .expect("subscribe");

    bus.publish(DeadLetterMetricEvent).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let value = counter_value(&snapshot, "eventbus.dead_letter", &[("event", type_name::<DeadLetterMetricEvent>())]);
    assert_eq!(value, 0, "dead letter counter must not fire when dead_letter=false");
}

#[tokio::test(flavor = "current_thread")]
async fn dead_letter_counter_includes_handler_label_when_named() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    struct NamedFailHandler;
    impl EventHandler<DeadLetterMetricEvent> for NamedFailHandler {
        async fn handle(&self, _: &DeadLetterMetricEvent, _bus: &EventBus) -> HandlerResult {
            Err("always fail".into())
        }
        fn name(&self) -> Option<&'static str> {
            Some("named-fail-handler")
        }
    }

    let bus = EventBus::builder().build().expect("valid config");
    let _sub = bus.subscribe::<DeadLetterMetricEvent, _, _>(NamedFailHandler).expect("subscribe");

    bus.publish(DeadLetterMetricEvent).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let value = counter_value(
        &snapshot,
        "eventbus.dead_letter",
        &[("event", type_name::<DeadLetterMetricEvent>()), ("handler", "named-fail-handler")],
    );
    assert_eq!(value, 1, "dead letter counter must include handler label when handler is named");
    let errors = counter_value(
        &snapshot,
        "eventbus.handler.error",
        &[("event", type_name::<DeadLetterMetricEvent>()), ("handler", "named-fail-handler")],
    );
    assert_eq!(errors, 1, "handler.error uses the `handler` key (not `listener`)");
}

#[tokio::test(flavor = "current_thread")]
async fn metrics_snapshot_after_shutdown_contains_recorded_values() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let _sub = bus
        .subscribe::<MetricEvent, _, _>(|_event: &MetricEvent, _bus: &EventBus| Ok(()))
        .expect("subscribe");

    bus.publish(MetricEvent).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let value = counter_value(&snapshot, "eventbus.publish", &[("event", type_name::<MetricEvent>())]);
    assert_eq!(value, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn concurrent_publish_metrics_coherent() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let _sub = bus
        .subscribe::<MetricEvent, _, _>(|_event: &MetricEvent, _bus: &EventBus| Ok(()))
        .expect("subscribe");

    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..10 {
        let bus_cloned = bus.clone();
        tasks.spawn(async move {
            for _ in 0..20 {
                bus_cloned.publish(MetricEvent).await.expect("publish");
            }
        });
    }

    while let Some(result) = tasks.join_next().await {
        result.expect("task should not panic");
    }

    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let value = counter_value(&snapshot, "eventbus.publish", &[("event", type_name::<MetricEvent>())]);
    assert_eq!(value, 200);
}

#[tokio::test(flavor = "current_thread")]
async fn retry_counter_counts_retries_that_later_succeed() {
    #[derive(Clone)]
    struct FlakyEvent;

    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let policy = SubscriptionPolicy::default()
        .with_max_retries(2)
        .with_retry_strategy(jaeb::RetryStrategy::Fixed(std::time::Duration::from_millis(1)));
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let _sub = bus
        .subscribe_with_policy::<FlakyEvent, _, _>(
            move |_: &FlakyEvent, _: &EventBus| -> HandlerResult {
                if counter.fetch_add(1, Ordering::SeqCst) < 2 {
                    Err("flaky".into())
                } else {
                    Ok(())
                }
            },
            policy,
        )
        .expect("subscribe");

    bus.publish(FlakyEvent).await.expect("third attempt succeeds");
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let labels = [("event", type_name::<FlakyEvent>()), ("handler", "unnamed")];
    assert_eq!(counter_value(&snapshot, "eventbus.handler.retry", &labels), 2, "one per retry");
    assert_eq!(counter_value(&snapshot, "eventbus.handler.error", &labels), 0, "no terminal failure");
}

#[derive(Clone, Debug)]
struct UnheardEvent;

#[tokio::test(flavor = "current_thread")]
async fn publish_without_listeners_is_counted() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    bus.publish(UnheardEvent).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let value = counter_value(&snapshot, "eventbus.publish", &[("event", type_name::<UnheardEvent>())]);
    assert_eq!(value, 1);
}

fn gauge_value(entries: &SnapshotEntries, metric_name: &str) -> Option<f64> {
    entries.iter().find_map(|(key, _unit, _desc, value)| match value {
        DebugValue::Gauge(v) if key.key().name() == metric_name => Some(v.into_inner()),
        _ => None,
    })
}

#[derive(Clone, Debug)]
struct PermitEvent;

/// An async listener that holds its slot / permit for 20 ms.
fn slow_listener()
-> impl Fn(PermitEvent, EventBus) -> std::pin::Pin<Box<dyn std::future::Future<Output = HandlerResult> + Send>> + Send + Sync + 'static {
    |_event: PermitEvent, _bus: EventBus| {
        Box::pin(async {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            Ok(())
        })
    }
}

#[tokio::test(flavor = "current_thread")]
async fn listener_slot_wait_records_permit_wait_only_when_waiting() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let policy = SubscriptionPolicy::default().with_max_concurrent(1).with_name("slot");
    let _sub = bus.subscribe_with_policy(slow_listener(), policy).expect("subscribe");

    // The first publish takes the free slot (fast path, no sample); the second waits for it.
    bus.publish(PermitEvent).await.expect("publish fast");
    let snapshot = snapshotter.snapshot().into_vec();
    assert_eq!(
        histogram_samples(&snapshot, "eventbus.permit_wait_seconds", &[]),
        0,
        "fast path records nothing"
    );
    bus.publish(PermitEvent).await.expect("publish after wait");
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let event = type_name::<PermitEvent>();
    let listener = [("event", event), ("handler", "slot"), ("kind", "listener")];
    assert_eq!(histogram_samples(&snapshot, "eventbus.permit_wait_seconds", &listener), 1);
    assert_eq!(histogram_samples(&snapshot, "eventbus.permit_wait_seconds", &[("kind", "bus")]), 0);
    let (_, unit, ..) = snapshot
        .iter()
        .find(|(key, ..)| key.key().name() == "eventbus.permit_wait_seconds")
        .expect("permit wait histogram");
    assert_eq!(*unit, Some(metrics::Unit::Seconds));
}

#[tokio::test(flavor = "current_thread")]
async fn bus_permit_wait_records_permit_wait() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().max_concurrent_async(1).build().expect("valid config");
    let _sub = bus.subscribe(slow_listener()).expect("subscribe");

    bus.publish(PermitEvent).await.expect("publish fast");
    bus.publish(PermitEvent).await.expect("publish after wait");
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let bus_kind = [("event", type_name::<PermitEvent>()), ("handler", "unnamed"), ("kind", "bus")];
    assert_eq!(histogram_samples(&snapshot, "eventbus.permit_wait_seconds", &bus_kind), 1);
    assert_eq!(histogram_samples(&snapshot, "eventbus.permit_wait_seconds", &[("kind", "listener")]), 0);
    assert_eq!(counter_value(&snapshot, "eventbus.permit_timeout", &[]), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn permit_timeout_is_counted_and_its_wait_recorded() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let release = Arc::new(tokio::sync::Notify::new());
    let gate = Arc::clone(&release);
    let bus = EventBus::builder()
        .max_concurrent_async(1)
        .publish_permit_timeout(std::time::Duration::from_millis(10))
        .build()
        .expect("valid config");
    let _sub = bus
        .subscribe(move |_event: PermitEvent, _bus: EventBus| {
            let gate = Arc::clone(&gate);
            async move {
                gate.notified().await;
                Ok(())
            }
        })
        .expect("subscribe");

    bus.publish(PermitEvent).await.expect("publish takes the permit");
    let err = bus.publish(PermitEvent).await.expect_err("permit wait times out");
    assert!(matches!(err, jaeb::EventBusError::PermitTimeout { .. }), "got {err:?}");
    release.notify_one();
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    let labels = [("event", type_name::<PermitEvent>()), ("handler", "unnamed"), ("kind", "bus")];
    assert_eq!(counter_value(&snapshot, "eventbus.permit_timeout", &labels), 1);
    assert_eq!(
        histogram_samples(&snapshot, "eventbus.permit_wait_seconds", &labels),
        1,
        "a timed-out wait is still a wait"
    );
}

#[derive(Clone, Debug)]
struct StreamedEvent;

#[tokio::test(flavor = "current_thread")]
async fn stream_lag_counts_every_dropped_event() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let _stream = bus.stream_with_capacity::<StreamedEvent>(2);
    for _ in 0..5 {
        bus.publish(StreamedEvent).await.expect("publish");
    }
    bus.shutdown().await.expect("shutdown");

    let snapshot = snapshotter.snapshot().into_vec();
    assert_eq!(
        counter_value(&snapshot, "eventbus.stream.lagged", &[("event", type_name::<StreamedEvent>())]),
        3
    );
}

#[derive(Clone, Debug)]
struct ScheduledEvent;

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn scheduled_pending_gauge_drops_when_fired() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let scheduled = bus.publish_after(std::time::Duration::from_millis(10), ScheduledEvent).expect("schedule");
    assert_eq!(gauge_value(&snapshotter.snapshot().into_vec(), "eventbus.scheduled.pending"), Some(1.0));

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(!scheduled.is_pending(), "fired");
    // The debugging snapshot drains (resets gauges to 0), so this one holds the delta since the last.
    let snapshot = snapshotter.snapshot().into_vec();
    assert_eq!(gauge_value(&snapshot, "eventbus.scheduled.pending"), Some(-1.0), "1 -> 0");
    assert_eq!(
        counter_value(&snapshot, "eventbus.scheduled.cancelled", &[]),
        0,
        "firing is not a cancellation"
    );
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn scheduled_cancellations_are_counted() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);

    let bus = EventBus::builder().build().expect("valid config");
    let delay = std::time::Duration::from_secs(60);
    let cancelled = bus.publish_after(delay, ScheduledEvent).expect("schedule");
    let _by_shutdown = bus.publish_after(delay, ScheduledEvent).expect("schedule");
    assert!(cancelled.cancel());
    assert!(!cancelled.cancel(), "second cancel is a no-op");
    let labels = [("event", type_name::<ScheduledEvent>())];
    let snapshot = snapshotter.snapshot().into_vec();
    assert_eq!(counter_value(&snapshot, "eventbus.scheduled.cancelled", &labels), 1, "explicit cancel");
    // The debugging snapshot drains, so later snapshots hold deltas.
    let mut pending = gauge_value(&snapshot, "eventbus.scheduled.pending").expect("gauge");

    bus.shutdown().await.expect("shutdown");
    // Let both background tasks observe the cancel / shutdown and end.
    tokio::time::sleep(std::time::Duration::from_millis(1)).await;

    let snapshot = snapshotter.snapshot().into_vec();
    assert_eq!(
        counter_value(&snapshot, "eventbus.scheduled.cancelled", &labels),
        1,
        "cancelled by shutdown"
    );
    pending += gauge_value(&snapshot, "eventbus.scheduled.pending").expect("gauge");
    assert_eq!(pending, 0.0, "nothing pending");
}
