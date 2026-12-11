#![allow(deprecated)]
use jaeb::{HandlerResult, handler};
struct E;

fn never(_: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    false
}

#[handler(retry_if = never)]
fn on_e(_e: &E) -> HandlerResult {
    Ok(())
}

fn main() {}
