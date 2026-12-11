//! Retry strategy attributes with `retries = 0` should fail (they would never apply).
#![allow(deprecated)]
use jaeb::{HandlerResult, handler};

#[derive(Clone)]
struct MyEvent;

#[handler(retries = 0, retry_strategy = "fixed", retry_base_ms = 5)]
async fn on_event(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
