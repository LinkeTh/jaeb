#[cfg(feature = "metrics")]
use metrics::{Unit, describe_counter, describe_histogram, histogram};

/// Register help text and units with the installed recorder (Prometheus `# HELP` / `# UNIT`).
/// Called at every bus build: descriptions only reach a recorder installed before the call.
#[cfg(feature = "metrics")]
pub(crate) fn describe() {
    describe_counter!(
        "eventbus.publish",
        Unit::Count,
        "Accepted publishes, including dead letters and ones middleware rejects"
    );
    describe_histogram!("eventbus.handler.duration_seconds", Unit::Seconds, "Duration of one listener attempt");
    describe_counter!("eventbus.handler.error", Unit::Count, "Terminal listener failures (after retries)");
    describe_counter!("eventbus.handler.retry", Unit::Count, "Listener retries");
    describe_counter!(
        "eventbus.handler.dropped",
        Unit::Count,
        "Events dropped because the listener was at its max_concurrent limit"
    );
    describe_counter!("eventbus.dead_letter", Unit::Count, "Dead letters created");
}

#[cfg(feature = "metrics")]
pub(crate) struct TimerGuard {
    start: std::time::Instant,
    event: &'static str,
    handler: metrics::SharedString,
}

#[cfg(feature = "metrics")]
impl TimerGuard {
    pub fn start(event: &'static str, handler: metrics::SharedString) -> Self {
        Self {
            start: std::time::Instant::now(),
            event,
            handler,
        }
    }
}

#[cfg(feature = "metrics")]
impl Drop for TimerGuard {
    fn drop(&mut self) {
        let dur = self.start.elapsed();
        histogram!("eventbus.handler.duration_seconds", "event" => self.event, "handler" => self.handler.clone()).record(dur.as_secs_f64());
    }
}
