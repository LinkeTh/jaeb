//! `retry_if` paths named like the registrar's locals and parameters (`handler`, `bus`,
//! `app`) must resolve to the user's functions, not to generated bindings. Also checks
//! that `Component<T>` params are lent as `Component<&T>`.

use jaeb::HandlerResult;
use summer::extractor::Component;
use summer_jaeb::event_listener;

type Error = dyn std::error::Error + Send + Sync + 'static;

#[derive(Clone)]
pub struct Ev;

#[derive(Clone)]
pub struct Db;

pub fn handler(_: &Error) -> bool {
    true
}

pub fn bus(_: &Error) -> bool {
    true
}

pub fn app(_: &Error) -> bool {
    true
}

#[event_listener(retries = 1, retry_if = handler)]
async fn with_component(_e: &Ev, Component(db): Component<Db>) -> HandlerResult {
    let _: &Db = db;
    Ok(())
}

#[event_listener(retries = 1, retry_if = bus)]
async fn without_component(_e: &Ev) -> HandlerResult {
    Ok(())
}

#[event_listener(retries = 1, retry_if = app)]
fn sync_with_component(_e: &Ev, Component(_db): Component<Db>) -> HandlerResult {
    Ok(())
}

fn main() {
    // The kept function takes a borrowed component.
    let _ = sync_with_component(&Ev, Component(&Db));
}
