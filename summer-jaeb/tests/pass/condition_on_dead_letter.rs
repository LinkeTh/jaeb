//! `order` and `condition` are allowed on DeadLetter listeners, sync and async.

use jaeb::{DeadLetter, HandlerResult};
use summer_jaeb::event_listener;

fn only_orders(event: &DeadLetter) -> bool {
    event.event.name().ends_with("Order")
}

#[event_listener(condition = only_orders, order = -2147483648, name = "first")]
fn on_dead_letter(event: &DeadLetter) -> HandlerResult {
    let _ = event;
    Ok(())
}

#[event_listener(order = 5)]
async fn later_dead_letter(event: &DeadLetter) -> HandlerResult {
    let _ = event;
    Ok(())
}

fn main() {}
