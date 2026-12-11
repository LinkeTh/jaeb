//! `retry_max_ms` below `retry_base_ms` should fail (every retry would wait a flat max).
#![allow(deprecated)]
use jaeb::{HandlerResult, handler};

#[derive(Clone)]
struct MyEvent;

#[handler(retries = 2, retry_strategy = "exponential", retry_base_ms = 500, retry_max_ms = 100)]
async fn on_event(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
