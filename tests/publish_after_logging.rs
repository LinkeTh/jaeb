//! `publish_after.cancelled` logging. Own test binary: tracing caches callsite interest process-wide, so a
//! test logging the same event without a subscriber on another thread could hide it from this capture.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jaeb::{EventBus, HandlerResult, SyncEventHandler};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

#[derive(Clone)]
struct Tick;

struct Count(Arc<AtomicUsize>);

impl SyncEventHandler<Tick> for Count {
    fn handle(&self, _event: &Tick, _bus: &EventBus) -> HandlerResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

type Captured = Arc<Mutex<Vec<(Level, String, Option<u64>)>>>;

struct Capture(Captured);

#[derive(Default)]
struct Fields {
    message: String,
    count: Option<u64>,
}

impl Visit for Fields {
    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "count" {
            self.count = Some(value);
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        }
    }
}

impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0
            .lock()
            .expect("lock captured")
            .push((*event.metadata().level(), fields.message, fields.count));
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn shutdown_cancels_pending_and_logs_once() {
    let captured = Captured::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(Capture(Arc::clone(&captured))));

    let bus = EventBus::builder().build().expect("build bus");
    let count = Arc::new(AtomicUsize::new(0));
    let _ = bus.subscribe(Count(Arc::clone(&count))).expect("subscribe");
    let _a = bus.publish_after(Duration::from_secs(10), Tick).expect("schedule a");
    let _b = bus.publish_after(Duration::from_secs(20), Tick).expect("schedule b");
    assert_eq!(bus.stats().scheduled_pending, 2);

    bus.shutdown().await.expect("shutdown");
    bus.shutdown().await.expect("second shutdown");
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(count.load(Ordering::SeqCst), 0, "listener never runs");
    assert_eq!(bus.stats().scheduled_pending, 0);

    let captured = captured.lock().expect("lock captured");
    let cancelled: Vec<_> = captured.iter().filter(|(_, msg, _)| msg == "publish_after.cancelled").collect();
    assert_eq!(cancelled.len(), 1, "logged once, got {captured:?}");
    assert_eq!(cancelled[0].0, Level::WARN);
    assert_eq!(cancelled[0].2, Some(2));
}
