#![allow(deprecated)]
use jaeb::{DeadLetter, EventBus, HandlerResult, dead_letter_handler};
#[dead_letter_handler]
fn on_dead_letter(_dl: &DeadLetter) -> HandlerResult {
    Ok(())
}

fn main() {
    let _ = EventBus::builder().handler(OnDeadLetterHandler).build();
}
