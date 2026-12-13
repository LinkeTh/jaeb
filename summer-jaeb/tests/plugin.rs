//! Runs `SummerJaeb::build` inside a real summer `App`: config mapping, component injection,
//! inventory registration, policy attributes and the shutdown hook.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{DeadLetter, EventBus, HandlerResult, RetryStrategy};
use summer::app::AppBuilder;
use summer::extractor::Component;
use summer::plugin::{ComponentRegistry, MutableComponentRegistry, Plugin};
use summer::{App, async_trait};
use summer_jaeb::{SummerJaeb, event_listener};
use tokio::sync::oneshot;

#[derive(Clone, Debug)]
struct Ping;

/// Component injected into the listener; counts its calls.
#[derive(Clone, Default)]
struct Probe(Arc<AtomicUsize>);

struct ProbePlugin;

#[async_trait]
impl Plugin for ProbePlugin {
    async fn build(&self, app: &mut AppBuilder) {
        app.add_component(Probe::default());
    }

    fn name(&self) -> &str {
        "ProbePlugin"
    }
}

#[event_listener(name = "on_ping", retries = 2, retry_strategy = "fixed", retry_base_ms = 50, order = 7)]
async fn on_ping(_event: &Ping, Component(probe): Component<Probe>) -> HandlerResult {
    probe.0.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

/// Dead-letter listeners accept `order` (and `condition`); the order must reach the bus.
#[event_listener(order = -3)]
fn on_dead_letter(_event: &DeadLetter) -> HandlerResult {
    Ok(())
}

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(600);

#[tokio::test]
async fn summer_app_runs_listener_and_shutdown_hook() {
    let (app_tx, app_rx) = oneshot::channel::<Arc<App>>();
    let (done_tx, done_rx) = oneshot::channel::<()>();

    let mut builder = App::new();
    builder
        // Distinct timeouts, so swapping them in the config mapping shows up in `shutdown_deadline()`.
        .use_config_str("[jaeb]\nhandler_timeout_ms = 5000\nshutdown_timeout_ms = 600000\n")
        .add_plugin(ProbePlugin)
        .add_plugin(SummerJaeb::new().with_dependency("ProbePlugin"))
        // `run` returns once its schedulers do, then runs the shutdown hooks.
        .add_scheduler(move |app| {
            Box::new(async move {
                let _ = app_tx.send(app);
                let _ = done_rx.await;
                Ok("test scheduler done".to_string())
            })
        });

    let checks = async {
        let app = app_rx.await.expect("scheduler should hand over the built app");
        let bus: EventBus = app.get_component().expect("SummerJaeb should register the EventBus component");
        let probe: Probe = app.get_component().expect("ProbePlugin should register the Probe component");

        let stats = bus.stats();
        let listeners = stats
            .subscriptions_by_event
            .get(std::any::type_name::<Ping>())
            .expect("on_ping should be registered via inventory");
        assert_eq!(listeners.len(), 1, "exactly one Ping listener");
        let info = &listeners[0];
        assert_eq!(info.name, Some("on_ping"));
        assert!(info.is_async, "on_ping is an async listener");
        assert_eq!(info.policy.max_retries, 2);
        assert_eq!(info.policy.retry_strategy, RetryStrategy::Fixed(Duration::from_millis(50)));
        assert_eq!(info.policy.order, 7);
        let dead_letters = stats
            .subscriptions_by_event
            .get(std::any::type_name::<DeadLetter>())
            .expect("on_dead_letter should be registered via inventory");
        assert_eq!(dead_letters[0].policy.order, -3, "dead-letter listener order");
        assert!(!dead_letters[0].policy.dead_letter, "dead-letter listeners never emit dead letters");

        bus.publish(Ping).await.expect("publish Ping");
        tokio::time::timeout(Duration::from_secs(5), bus.wait_idle())
            .await
            .expect("bus should go idle");
        assert_eq!(probe.0.load(Ordering::SeqCst), 1, "listener should run once with the injected Probe");
        assert!(bus.is_running(), "bus runs until the shutdown hook");

        let before_shutdown = tokio::time::Instant::now();
        done_tx.send(()).expect("scheduler should be waiting");
        (bus, before_shutdown)
    };

    let ((), (bus, before_shutdown)) = tokio::join!(builder.run(), checks);
    let after_shutdown = tokio::time::Instant::now();

    assert!(!bus.is_running(), "the shutdown hook should shut the bus down");
    let deadline = bus.shutdown_deadline().expect("shutdown_timeout_ms is bounded");
    // The deadline is the moment the hook called `shutdown()` plus `shutdown_timeout_ms`.
    assert!(
        deadline >= before_shutdown + SHUTDOWN_TIMEOUT && deadline <= after_shutdown + SHUTDOWN_TIMEOUT,
        "shutdown deadline should come from shutdown_timeout_ms (600 s), got {:?} after shutdown started",
        deadline - before_shutdown
    );
}
