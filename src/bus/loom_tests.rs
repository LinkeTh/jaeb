//! Loom models of the dispatch counter + closed bit (`begin_dispatch`, `close_dispatches`, guard drop + drain).
//! Run: `RUSTFLAGS="--cfg jaeb_loom" cargo test --release --lib loom_tests` (see `crate::sync`).

use std::sync::Arc;

use futures_util::FutureExt;
use loom::sync::atomic::AtomicBool;
use loom::thread;

use crate::error::EventBusError;
use crate::sync::Ordering;

use super::EventBus;

fn bus() -> EventBus {
    EventBus::builder().shutdown_timeout_unbounded().build().expect("bus builds")
}

/// The drain (register `notified`, then check the count) never misses the wake-up of the last guard drop.
#[test]
fn drain_never_misses_last_dispatch() {
    loom::model(|| {
        let bus = bus();
        let first = bus.begin_owned_dispatch().expect("open bus accepts");
        let second = bus.begin_owned_dispatch().expect("open bus accepts");
        let t1 = thread::spawn(move || drop(first));
        let t2 = thread::spawn(move || drop(second));

        assert!(bus.inner.close_dispatches(), "first close");
        let _registered = bus.inner.register_drain_waiter();
        let notified = bus.inner.dispatches_drained.notified();
        let drained = bus.inner.drained_after_register();

        t1.join().expect("thread");
        t2.join().expect("thread");
        assert!(
            drained || notified.now_or_never().is_some(),
            "drain saw work in flight but was never woken"
        );
        assert_eq!(bus.inner.dispatches_in_flight(), 0, "counter back to zero");
    });
}

/// A publish racing shutdown is either rejected, or counted before the drain can observe zero.
#[test]
fn begin_dispatch_races_close() {
    loom::model(|| {
        let bus = bus();
        let running = Arc::new(AtomicBool::new(false));
        let publisher = thread::spawn({
            let bus = bus.clone();
            let running = Arc::clone(&running);
            move || match bus.begin_dispatch() {
                Ok(guard) => {
                    running.store(true, Ordering::Relaxed);
                    running.store(false, Ordering::Relaxed);
                    drop(guard);
                    true
                }
                Err(EventBusError::Stopped) => false,
                Err(err) => panic!("unexpected error: {err}"),
            }
        });

        assert!(bus.inner.close_dispatches(), "first close");
        if bus.inner.dispatches_in_flight() == 0 {
            // Drain finished: nothing may be running now or start later.
            assert!(!running.load(Ordering::Relaxed), "dispatch running after the drain saw zero");
        }
        let accepted = publisher.join().expect("thread");
        assert!(bus.inner.is_stopped());
        assert_eq!(bus.inner.dispatches_in_flight(), 0, "counter back to zero (accepted: {accepted})");
        assert!(matches!(bus.begin_dispatch(), Err(EventBusError::Stopped)), "closed bus rejects");
    });
}

/// Concurrent shutdowns: exactly one closes, and an in-flight dispatch keeps its count across the close.
#[test]
fn close_dispatches_once() {
    loom::model(|| {
        let bus = bus();
        let guard = bus.begin_owned_dispatch().expect("open bus accepts");
        let other = thread::spawn({
            let bus = bus.clone();
            move || bus.inner.close_dispatches()
        });
        let mine = bus.inner.close_dispatches();
        let theirs = other.join().expect("thread");
        assert!(mine ^ theirs, "exactly one close wins");
        assert_eq!(bus.inner.dispatches_in_flight(), 1, "closed bit does not disturb the count");
        drop(guard);
        assert_eq!(bus.inner.dispatches_in_flight(), 0);
        assert!(bus.inner.is_stopped());
    });
}
