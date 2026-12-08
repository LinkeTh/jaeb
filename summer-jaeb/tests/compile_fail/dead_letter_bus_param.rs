//! A `bus: &EventBus` parameter on a DeadLetter listener should fail.

use jaeb::{DeadLetter, EventBus, HandlerResult};
use summer_jaeb::event_listener;

#[event_listener]
fn on_dead_letter(event: &DeadLetter, bus: &EventBus) -> HandlerResult {
    let _ = (event, bus);
    Ok(())
}

fn main() {}
