#[cfg(feature = "metrics")]
use metrics::histogram;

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
        histogram!("eventbus.handler.duration", "event" => self.event, "handler" => self.handler.clone()).record(dur.as_secs_f64());
    }
}
