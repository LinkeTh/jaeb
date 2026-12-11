//! `when_full` on a sync handler has no effect and should fail.
#![allow(deprecated)]
use jaeb::{HandlerResult, handler};

#[derive(Clone)]
struct MyEvent;

#[handler(max_concurrent = 1, when_full = "drop")]
fn on_event(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
