//! A `condition` that does not take `&EventType` should fail at the attribute value.
#![allow(deprecated)]
use jaeb::{HandlerResult, handler};

struct MyEvent;
struct OtherEvent;

fn is_other(_: &OtherEvent) -> bool {
    true
}

#[handler(condition = is_other)]
fn on_event(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
