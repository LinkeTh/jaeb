//! A `condition` returning something other than `bool` should fail at the attribute value.

use jaeb::HandlerResult;
use summer_jaeb::event_listener;

#[derive(Clone)]
struct MyEvent;

fn amount(_: &MyEvent) -> u64 {
    1
}

#[event_listener(condition = amount)]
async fn on_event(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
