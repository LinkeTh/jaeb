//! Async `DeadLetter` listeners compile, with and without components.

use jaeb::{DeadLetter, HandlerResult};
use summer::extractor::Component;
use summer_jaeb::event_listener;

#[derive(Clone)]
struct Db;

#[event_listener]
async fn on_dead_letter(event: &DeadLetter) -> HandlerResult {
    let _ = event;
    Ok(())
}

#[event_listener(name = "audit")]
async fn audit_dead_letter(event: &DeadLetter, Component(db): Component<Db>) -> HandlerResult {
    let _ = (event, db);
    Ok(())
}

fn main() {}
