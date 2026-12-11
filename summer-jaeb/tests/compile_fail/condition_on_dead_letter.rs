//! `condition` on a DeadLetter listener should fail.

use jaeb::{DeadLetter, HandlerResult};
use summer_jaeb::event_listener;

fn only_orders(event: &DeadLetter) -> bool {
    event.event.name().ends_with("Order")
}

#[event_listener(condition = only_orders)]
fn on_dead_letter(event: &DeadLetter) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
