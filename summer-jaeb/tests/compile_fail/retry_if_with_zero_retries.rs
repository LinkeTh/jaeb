//! `retry_if` with `retries = 0` should fail (it would never apply).

use jaeb::HandlerResult;
use summer_jaeb::event_listener;

#[derive(Clone)]
struct MyEvent;

fn never(_: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    false
}

#[event_listener(retries = 0, retry_if = never)]
async fn on_event(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
