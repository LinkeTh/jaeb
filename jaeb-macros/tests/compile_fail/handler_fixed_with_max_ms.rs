//! `retry_max_ms` has no effect with the fixed strategy and is rejected.
#![allow(deprecated)]
use jaeb::{HandlerResult, handler};

#[derive(Clone)]
struct MyEvent;

#[handler(retries = 3, retry_strategy = "fixed", retry_base_ms = 100, retry_max_ms = 5000)]
async fn on_event(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
