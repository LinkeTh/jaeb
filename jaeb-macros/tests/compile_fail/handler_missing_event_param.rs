//! Missing event parameter should fail.
#![allow(deprecated)]
use jaeb::{HandlerResult, handler};

#[handler]
async fn on_event() -> HandlerResult {
    Ok(())
}

fn main() {}
