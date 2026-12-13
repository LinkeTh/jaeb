//! Loom models of the observer store (`next()` waiters, stream/recorder sinks) and its lock-free observed-types fast path.
//! Run: `RUSTFLAGS="--cfg jaeb_loom" cargo test --release --lib loom_tests` (see `crate::sync`).

use std::any::TypeId;
use std::sync::Arc;

use loom::sync::atomic::AtomicBool;
use loom::thread;
use tokio::sync::oneshot;

use super::{NextWaiters, Observer, Sink, SinkHandle};
use crate::registry::types::EventType;
use crate::sync::Ordering;

fn event(n: u32) -> EventType {
    Arc::new(n)
}

const TYPE: fn() -> TypeId = TypeId::of::<u32>;

/// `add` racing shutdown (`stopped` flag, then `clear`): nothing is left registered afterwards.
#[test]
fn add_never_slips_in_after_clear() {
    loom::model(|| {
        let waiters = Arc::new(NextWaiters::default());
        let stopped = Arc::new(AtomicBool::new(false));
        let (tx, mut rx) = oneshot::channel();
        let adder = thread::spawn({
            let waiters = Arc::clone(&waiters);
            let stopped = Arc::clone(&stopped);
            move || waiters.add(TYPE(), Observer::Once(tx), || stopped.load(Ordering::Acquire)).is_some()
        });
        stopped.store(true, Ordering::Release);
        waiters.clear();
        let added = adder.join().expect("thread");
        assert_eq!(waiters.len(), 0, "observer left behind after clear (added: {added})");
        assert!(rx.try_recv().is_err(), "sender dropped: the future resolves to Stopped");
    });
}

/// Two publishes and the future's own unregister race for one `next()` waiter: it gets at most one event,
/// and the map holds no type missing from the observed set.
#[test]
fn first_publish_wins() {
    loom::model(|| {
        let waiters = Arc::new(NextWaiters::default());
        let (tx, mut rx) = oneshot::channel();
        let id = waiters.add(TYPE(), Observer::Once(tx), || false).expect("open");
        let publishers: Vec<_> = (1..=2)
            .map(|n| {
                let waiters = Arc::clone(&waiters);
                thread::spawn(move || waiters.wake(TYPE(), &event(n)))
            })
            .collect();
        waiters.remove(TYPE(), id);
        for publisher in publishers {
            publisher.join().expect("thread");
        }
        assert_eq!(waiters.len(), 0, "observer left behind; observed set covers the map");
        // Either a publish took it first (one event), or the unregister did (closed).
        if let Ok(got) = rx.try_recv() {
            assert!(matches!(got.downcast_ref::<u32>(), Some(1 | 2)));
        }
    });
}

/// The lock-free `observes` fast path never skips a sink whose registration happened before the publish.
#[test]
fn wake_sees_completed_add() {
    loom::model(|| {
        let waiters = Arc::new(NextWaiters::default());
        let sink = Sink::new(None, "Ping");
        let registered = Arc::new(AtomicBool::new(false));
        let subscriber = thread::spawn({
            let waiters = Arc::clone(&waiters);
            let sink = Arc::clone(&sink);
            let registered = Arc::clone(&registered);
            move || {
                waiters.add(TYPE(), Observer::Sink(SinkHandle(sink)), || false).expect("open");
                registered.store(true, Ordering::Release);
            }
        });
        let published_after_add = registered.load(Ordering::Acquire);
        waiters.wake(TYPE(), &event(7));
        subscriber.join().expect("thread");
        if published_after_add {
            assert_eq!(sink.lock().events.len(), 1, "fast path skipped a registered sink");
        }
        assert_eq!(waiters.len(), 1);
        waiters.clear();
        assert!(sink.lock().closed, "clear closes the sink");
    });
}
