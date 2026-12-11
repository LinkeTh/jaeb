//! `retry_if` paths named like the descriptor's locals and parameters (`handler`, `bus`,
//! `deps`) must resolve to the user's functions, not to generated bindings.
#![allow(deprecated)]

use jaeb::{Dep, HandlerResult, handler};

type Error = dyn std::error::Error + Send + Sync + 'static;

#[derive(Clone)]
pub struct Ev;

pub fn handler(_: &Error) -> bool {
    true
}

pub fn bus(_: &Error) -> bool {
    true
}

pub fn deps(_: &Error) -> bool {
    true
}

#[handler(retries = 1, retry_if = handler)]
async fn with_dep(_e: &Ev, Dep(_x): Dep<u32>) -> HandlerResult {
    Ok(())
}

#[handler(retries = 1, retry_if = bus)]
async fn without_dep(_e: &Ev) -> HandlerResult {
    Ok(())
}

#[handler(retries = 1, retry_if = deps)]
fn sync_with_dep(_e: &Ev, Dep(_x): Dep<u32>) -> HandlerResult {
    Ok(())
}

fn main() {
    let _ = jaeb::EventBus::builder()
        .handler(WithDepHandler)
        .handler(WithoutDepHandler)
        .handler(SyncWithDepHandler);
}
