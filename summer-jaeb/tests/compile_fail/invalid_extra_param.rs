//! A non-`Component` extra parameter should fail.

use jaeb::HandlerResult;
use summer_jaeb::event_listener;

#[derive(Clone)]
struct MyEvent;

struct Db;

#[event_listener]
async fn on_event(event: &MyEvent, db: Db) -> HandlerResult {
    let _ = (event, db);
    Ok(())
}

fn main() {}
