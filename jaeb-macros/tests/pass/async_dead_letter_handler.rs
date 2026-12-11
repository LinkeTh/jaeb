//! `#[dead_letter_handler]` accepts `async fn`, with and without `Dep<T>` parameters.
#![allow(deprecated)]
use jaeb::{DeadLetter, Dep, HandlerResult, dead_letter_handler};

#[dead_letter_handler]
async fn on_dead_letter(event: &DeadLetter) -> HandlerResult {
    let _ = event;
    Ok(())
}

#[dead_letter_handler(name = "audit")]
pub async fn audit_dead_letter(_event: &DeadLetter, Dep(_x): Dep<u32>) -> HandlerResult {
    Ok(())
}

fn main() {
    let _ = jaeb::EventBus::builder()
        .dead_letter(OnDeadLetterHandler)
        .dead_letter(AuditDeadLetterHandler);
}
