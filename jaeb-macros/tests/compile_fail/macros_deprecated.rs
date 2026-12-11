//! Both standalone macros are deprecated: each use site gets a `deprecated` warning (denied here).
#![deny(deprecated)]

use jaeb::{DeadLetter, HandlerResult, dead_letter_handler, handler};

struct E;

#[handler]
fn on_e(_event: &E) -> HandlerResult {
    Ok(())
}

#[dead_letter_handler]
fn on_dead_letter(_event: &DeadLetter) -> HandlerResult {
    Ok(())
}

fn main() {}
