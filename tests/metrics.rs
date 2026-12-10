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
    let policy = bus.default_policy().with_max_concurrent(1).with_name("slow");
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
    // Every handler metric uses the `handler` key; an unnamed listener is labelled by its id.
    let labelled = counter_value(
        &snapshot,
        "eventbus.handler.error",
        &[("event", type_name::<RetryMetricEvent>()), ("handler", "listener #1")],
    );
    assert_eq!(labelled, 1, "unnamed listener must get handler=\"listener #1\"");
    let samples = histogram_samples(
        &snapshot,
        "eventbus.handler.duration_seconds",
        &[("event", type_name::<RetryMetricEvent>()), ("handler", "listener #1")],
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
    let labels = [("event", type_name::<FlakyEvent>()), ("handler", "listener #1")];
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
