//! Every `retry_strategy` value generates code that compiles.

use jaeb::HandlerResult;
use summer::extractor::Component;
use summer_jaeb::event_listener;

#[derive(Clone)]
struct MyEvent;

#[derive(Clone)]
struct Db;

#[event_listener(retries = 3, retry_strategy = "fixed", retry_base_ms = 10)]
fn fixed(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

#[event_listener(retries = 3, retry_strategy = "exponential", retry_base_ms = 10, retry_max_ms = 100)]
async fn exponential(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

#[event_listener(retries = 3, retry_strategy = "exponential_jitter", retry_base_ms = 10, retry_max_ms = 100)]
async fn exponential_jitter(event: &MyEvent, Component(db): Component<Db>) -> HandlerResult {
    let _ = (event, db);
    Ok(())
}

#[event_listener(retries = 3, retry_strategy = "exponential", retry_base_ms = 10, retry_max_ms = 100)]
fn exponential_sync(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
