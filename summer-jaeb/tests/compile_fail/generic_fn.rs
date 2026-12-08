//! Type generics are rejected up front.

use jaeb::HandlerResult;
use summer_jaeb::event_listener;

#[derive(Clone)]
struct MyEvent;

#[event_listener]
async fn on_event<T>(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
