//! `condition` compiles on sync and async listeners, with and without components.

use jaeb::HandlerResult;
use summer::extractor::Component;
use summer_jaeb::event_listener;

#[derive(Clone)]
struct MyEvent {
    amount: u64,
}

#[derive(Clone)]
struct Db;

mod filters {
    pub fn is_big(event: &super::MyEvent) -> bool {
        event.amount >= 100
    }
}

#[event_listener(condition = filters::is_big)]
fn sync_big(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

#[event_listener(condition = filters::is_big, order = 1)]
async fn async_big(event: &MyEvent, Component(db): Component<Db>) -> HandlerResult {
    let _ = (event, db);
    Ok(())
}

fn main() {}
