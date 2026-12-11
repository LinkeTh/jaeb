//! `when_full` without `max_concurrent` has no effect and should fail.
#![allow(deprecated)]
use jaeb::{HandlerResult, handler};

#[derive(Clone)]
struct MyEvent;

#[handler(when_full = "drop")]
async fn on_event(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
