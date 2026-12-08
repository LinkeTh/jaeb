//! A `&EventBus` parameter may come before `Component` parameters; argument order is kept.

use jaeb::{EventBus, HandlerResult};
use summer::extractor::Component;
use summer_jaeb::event_listener;

#[derive(Clone)]
struct MyEvent;

#[derive(Clone)]
struct Db;

#[event_listener]
async fn on_event(event: &MyEvent, bus: &EventBus, Component(db): Component<Db>) -> HandlerResult {
    let _ = (event, bus, db);
    Ok(())
}

#[event_listener]
fn on_event_sync(event: &MyEvent, Component(db): Component<Db>, bus: &EventBus) -> HandlerResult {
    let _ = (event, bus, db);
    Ok(())
}

fn main() {}
