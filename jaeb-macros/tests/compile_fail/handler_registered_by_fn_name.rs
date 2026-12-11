#![allow(deprecated)]
use jaeb::{EventBus, HandlerResult, handler};
struct E;

#[handler]
fn on_e(_e: &E) -> HandlerResult {
    Ok(())
}

fn main() {
    let _ = EventBus::builder().handler(on_e).build();
}
