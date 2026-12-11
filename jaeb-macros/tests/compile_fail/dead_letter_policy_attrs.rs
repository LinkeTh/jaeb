//! Policy attributes on dead-letter handler should fail.
#![allow(deprecated)]
use jaeb::{DeadLetter, HandlerResult, dead_letter_handler};

#[dead_letter_handler(dead_letter = false)]
fn on_dead_letter(event: &DeadLetter) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
