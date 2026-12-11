//! A function name whose PascalCase form starts with a digit cannot name the generated struct.
#![allow(deprecated)]
use jaeb::{HandlerResult, handler};

#[derive(Clone)]
struct MyEvent;

#[handler]
fn _1st(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
