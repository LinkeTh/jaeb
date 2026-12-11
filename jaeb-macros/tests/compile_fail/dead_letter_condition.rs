//! `condition` on a dead-letter handler should fail.
#![allow(deprecated)]
use jaeb::{DeadLetter, HandlerResult, dead_letter_handler};

fn only_orders(event: &DeadLetter) -> bool {
    event.event.name().ends_with("Order")
}

#[dead_letter_handler(condition = only_orders)]
fn on_dead_letter(event: &DeadLetter) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
