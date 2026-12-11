//! Type and const generics are rejected up front (lifetimes are fine).
#![allow(deprecated)]
use jaeb::{HandlerResult, dead_letter_handler, handler, DeadLetter};

#[derive(Clone)]
struct MyEvent;

#[handler]
async fn on_event<T>(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

#[handler]
fn on_event_const<const N: usize>(event: &MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

#[dead_letter_handler]
fn on_dead_letter<T>(event: &DeadLetter) -> HandlerResult {
    let _ = event;
    Ok(())
}

#[handler]
fn on_event_lifetime<'a>(event: &'a MyEvent) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
