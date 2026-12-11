//! Macro edge cases: raw-identifier function names, shadowed prelude names in the
//! caller's scope, and `Dep` bindings named like the generated code's locals.
#![allow(deprecated)] // the standalone macros are deprecated; still tested until removed.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jaeb::{Dep, Deps, EventBus, HandlerResult, handler};

#[derive(Clone, Debug)]
struct Ping;

#[derive(Clone)]
struct Counter(Arc<AtomicUsize>);

#[derive(Clone)]
struct Other(Arc<AtomicUsize>);

#[handler]
fn r#type(_e: &Ping, Dep(c): Dep<Counter>) -> HandlerResult {
    c.0.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

// `bus` and `deps` are the descriptor's own parameter names.
#[handler]
async fn named_like_locals(_e: &Ping, Dep(bus): Dep<Counter>, Dep(deps): Dep<Other>) -> HandlerResult {
    bus.0.fetch_add(1, Ordering::SeqCst);
    deps.0.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

mod shadowed {
    use jaeb::{HandlerResult, handler};

    #[allow(dead_code)]
    pub enum S {
        Some(u8),
        None,
    }
    #[allow(unused_imports)]
    use S::*;

    #[handler(name = "custom")]
    pub(crate) fn named(_e: &super::Ping) -> HandlerResult {
        Ok(())
    }

    #[handler(name = "")]
    pub(crate) async fn unnamed(_e: &super::Ping) -> HandlerResult {
        Ok(())
    }
}

#[tokio::test]
async fn edge_case_handlers_register_and_run() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));
    let other = Other(Arc::new(AtomicUsize::new(0)));

    let bus = EventBus::builder()
        .handler(TypeHandler)
        .handler(NamedLikeLocalsHandler)
        .handler(shadowed::NamedHandler)
        .handler(shadowed::UnnamedHandler)
        .deps(Deps::new().insert(counter.clone()).insert(other.clone()))
        .build()
        .expect("build should succeed");

    let mut names: Vec<_> = bus.stats().subscriptions_by_event.values().flatten().map(|info| info.name).collect();
    names.sort();
    assert_eq!(names, [None, Some("custom"), Some("named_like_locals"), Some("type")]);

    bus.publish(Ping).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(counter.0.load(Ordering::SeqCst), 2, "raw-ident and `Dep(bus)` handlers both ran");
    assert_eq!(other.0.load(Ordering::SeqCst), 1, "`Dep(deps)` received its own dependency");
}
