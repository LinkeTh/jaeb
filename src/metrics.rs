use metrics::{Unit, describe_counter, describe_gauge, describe_histogram, histogram};

/// Register help text and units with the installed recorder (Prometheus `# HELP` / `# UNIT`).
/// Called at every bus build: descriptions only reach a recorder installed before the call.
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
        "Events dropped because the listener was at its max_concurrent limit (WhenFull::Drop)"
    );
    describe_counter!("eventbus.dead_letter", Unit::Count, "Dead letters created");
    describe_histogram!(
        "eventbus.permit_wait_seconds",
        Unit::Seconds,
        "Time spent waiting for a full max_concurrent slot (kind=listener) or max_concurrent_async permit (kind=bus); waits only"
    );
    describe_counter!(
        "eventbus.permit_timeout",
        Unit::Count,
        "Permit waits that hit publish_permit_timeout (kind=listener or bus)"
    );
    describe_counter!(
        "eventbus.stream.lagged",
        Unit::Count,
        "Events dropped from a full event stream buffer because its consumer was too slow"
    );
    describe_gauge!(
        "eventbus.scheduled.pending",
        Unit::Count,
        "Scheduled publishes (publish_after) not yet fired or cancelled, across all buses; after shutdown it drops once the cancelled tasks run"
    );
    describe_counter!(
        "eventbus.scheduled.cancelled",
        Unit::Count,
        "Scheduled publishes cancelled before firing (cancel(), shutdown, or dropping the bus)"
    );
}

pub(crate) struct TimerGuard {
    start: std::time::Instant,
    event: &'static str,
    handler: metrics::SharedString,
}

impl TimerGuard {
    pub fn start(event: &'static str, handler: metrics::SharedString) -> Self {
        Self {
            start: std::time::Instant::now(),
            event,
            handler,
        }
    }
}

impl Drop for TimerGuard {
    fn drop(&mut self) {
        let dur = self.start.elapsed();
        histogram!("eventbus.handler.duration_seconds", "event" => self.event, "handler" => self.handler.clone()).record(dur.as_secs_f64());
    }
}

/// Records `eventbus.permit_wait_seconds` on drop, so a wait that times out or is cancelled is counted too.
pub(crate) struct PermitWaitTimer {
    start: std::time::Instant,
    event: &'static str,
    handler: metrics::SharedString,
    kind: &'static str,
}

impl PermitWaitTimer {
    pub fn start(event: &'static str, handler: metrics::SharedString, kind: &'static str) -> Self {
        Self {
            start: std::time::Instant::now(),
            event,
            handler,
            kind,
        }
    }
}

impl Drop for PermitWaitTimer {
    fn drop(&mut self) {
        let dur = self.start.elapsed();
        histogram!("eventbus.permit_wait_seconds", "event" => self.event, "handler" => self.handler.clone(), "kind" => self.kind)
            .record(dur.as_secs_f64());
    }
}
