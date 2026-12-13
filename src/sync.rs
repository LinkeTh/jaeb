//! Synchronization primitives of the lock-free core, swappable for [loom](https://docs.rs/loom) models.
//!
//! Normal builds re-export `std` atomics/`Mutex`, `arc_swap::ArcSwap` and `tokio::sync::Notify`. The concurrency model tests
//! (`loom_tests` modules) build with `--cfg jaeb_loom` and get loom's atomics/`Mutex` plus small loom-aware
//! stand-ins for `ArcSwap` and `Notify`, so loom explores every interleaving (and weak-memory outcome) of the counters, flags
//! and state machines that use them:
//!
//! ```text
//! RUSTFLAGS="--cfg jaeb_loom" cargo test --release --lib loom_tests
//! ```
//!
//! A custom cfg instead of `cfg(loom)`: tokio (and other dependencies) switch to loom internals under `cfg(loom)`.

#[cfg(not(all(test, jaeb_loom)))]
pub(crate) use arc_swap::ArcSwap;
#[cfg(not(all(test, jaeb_loom)))]
pub(crate) use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
#[cfg(not(all(test, jaeb_loom)))]
pub(crate) use std::sync::{Mutex, MutexGuard};
#[cfg(not(all(test, jaeb_loom)))]
pub(crate) use tokio::sync::Notify;

#[cfg(all(test, jaeb_loom))]
pub(crate) use loom::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
#[cfg(all(test, jaeb_loom))]
pub(crate) use loom::sync::{Mutex, MutexGuard};
#[cfg(all(test, jaeb_loom))]
pub(crate) use model::{ArcSwap, Notify};

#[cfg(all(test, jaeb_loom))]
mod model {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{Context, Poll};

    /// Loom stand-in for `arc_swap::ArcSwap` (not modelled by loom): a mutex-held `Arc`, giving the same
    /// guarantee the code relies on — a `load` that happens after a `store` sees that value or a later one.
    #[derive(Default)]
    pub(crate) struct ArcSwap<T> {
        value: loom::sync::Mutex<Arc<T>>,
    }

    impl<T> ArcSwap<T> {
        pub(crate) fn load(&self) -> Arc<T> {
            Arc::clone(&self.value.lock().unwrap())
        }

        pub(crate) fn store(&self, value: Arc<T>) {
            *self.value.lock().unwrap() = value;
        }
    }

    /// Loom stand-in for `tokio::sync::Notify` with its guarantees, not its waking: a `notified()` future is
    /// completed by every later `notify_waiters` (even if never polled) or by a stored `notify_one` permit.
    /// It never registers a waker, so models poll it with `now_or_never` after the threads joined.
    #[derive(Default)]
    pub(crate) struct Notify {
        state: loom::sync::Mutex<State>,
    }

    #[derive(Default)]
    struct State {
        /// Bumped by every `notify_waiters`.
        generation: u64,
        permit: bool,
    }

    impl Notify {
        pub(crate) fn new() -> Self {
            Self::default()
        }

        pub(crate) fn notify_waiters(&self) {
            self.state.lock().unwrap().generation += 1;
        }

        pub(crate) fn notify_one(&self) {
            self.state.lock().unwrap().permit = true;
        }

        pub(crate) fn notified(&self) -> Notified<'_> {
            let generation = self.state.lock().unwrap().generation;
            Notified { notify: self, generation }
        }
    }

    pub(crate) struct Notified<'a> {
        notify: &'a Notify,
        generation: u64,
    }

    impl Future for Notified<'_> {
        type Output = ();

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
            let mut state = self.notify.state.lock().unwrap();
            if state.generation != self.generation {
                return Poll::Ready(());
            }
            if std::mem::take(&mut state.permit) {
                return Poll::Ready(());
            }
            Poll::Pending
        }
    }
}
