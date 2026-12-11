#![allow(deprecated)]
use jaeb::{Dep, HandlerResult, handler};
struct E;
struct Db;

#[handler]
fn on_e(_e: &E, Dep(_db): Dep<Db>) -> HandlerResult {
    Ok(())
}

fn main() {}
