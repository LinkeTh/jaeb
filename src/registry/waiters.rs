use std::any::TypeId;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, PoisonError};
use std::task::Waker;

use tokio::sync::{Notify, oneshot};

use super::types::EventType;
use crate::sync::{ArcSwap, Mutex, MutexGuard};

/// Pending [`EventBus::next`](crate::EventBus::next) futures, [`EventBus::stream`](crate::EventBus::stream)s and
/// test recorders, kept outside the registry snapshot so registering or dropping one is O(1) and never rebuilds the
/// snapshot. Not listeners: hidden from `stats()`.
#[derive(Default)]
pub(crate) struct NextWaiters {
    /// Every type observed since the last `clear` (a superset of `by_type`'s keys), grown under the lock: lets a
    /// publish of a never-observed type skip the lock, even while other types are observed. Types are not removed
    /// when their last observer goes, so a `next()` loop does not rewrite the set per event; a stale entry only
    /// costs the lock (`wake` re-checks the map).
    observed: ArcSwap<HashSet<TypeId>>,
    state: Mutex<WaiterState>,
}

#[derive(Default)]
struct WaiterState {
    next_id: u64,
    by_type: HashMap<TypeId, HashMap<u64, Observer>>,
}

/// One registered observer of an event type.
pub(crate) enum Observer {
    /// `next()`: takes exactly one event, then is removed.
    Once(oneshot::Sender<EventType>),
    /// `stream()` / `record()`: gets every event until unregistered or the bus stops.
    Sink(SinkHandle),
}

/// The bus's end of a [`Sink`]: dropping it (unregister, shutdown clear, bus dropped) closes the sink.
pub(crate) struct SinkHandle(pub(crate) Arc<Sink>);

impl Drop for SinkHandle {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Buffer shared between the bus and one stream or recorder. Bounded sinks drop their oldest event when full
/// (counted as missed); unbounded sinks (recorders) never lose events.
pub(crate) struct Sink {
    capacity: Option<usize>,
    /// `eventbus.stream.lagged` label.
    #[cfg(feature = "metrics")]
    event_name: &'static str,
    state: Mutex<SinkState>,
    /// Woken on every push and on close (recorder `wait_for`).
    pub(crate) notify: Notify,
}

#[derive(Default)]
pub(crate) struct SinkState {
    pub(crate) events: VecDeque<EventType>,
    pub(crate) missed: u64,
    pub(crate) closed: bool,
    /// The stream task to wake on push or close.
    pub(crate) waker: Option<Waker>,
}

impl Sink {
    pub(crate) fn new(capacity: Option<usize>, #[cfg_attr(not(feature = "metrics"), allow(unused_variables))] event_name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            capacity,
            #[cfg(feature = "metrics")]
            event_name,
            state: Mutex::default(),
            notify: Notify::new(),
        })
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, SinkState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, event: &EventType) {
        let mut state = self.lock();
        if self.capacity.is_some_and(|cap| state.events.len() >= cap) {
            state.events.pop_front();
            state.missed += 1;
            #[cfg(feature = "metrics")]
            metrics::counter!("eventbus.stream.lagged", "event" => self.event_name).increment(1);
        }
        state.events.push_back(Arc::clone(event));
        let waker = state.waker.take();
        drop(state);
        self.wake(waker);
    }

    pub(crate) fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        let waker = state.waker.take();
        drop(state);
        self.wake(waker);
    }

    fn wake(&self, waker: Option<Waker>) {
        if let Some(waker) = waker {
            waker.wake();
        }
        self.notify.notify_waiters();
    }
}

impl NextWaiters {
    fn lock(&self) -> MutexGuard<'_, WaiterState> {
        // Nothing panics under the lock; recover anyway.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `event_type` has an observer. Lock-free; sees every `add` that returned before the call.
    pub(crate) fn observes(&self, event_type: TypeId) -> bool {
        self.observed.load().contains(&event_type)
    }

    /// Register an observer unless `stopped()` (checked under the lock, so nothing slips in after `clear`).
    /// On refusal the observer is dropped, which closes a sink.
    pub(crate) fn add(&self, event_type: TypeId, observer: Observer, stopped: impl FnOnce() -> bool) -> Option<u64> {
        let mut state = self.lock();
        if stopped() {
            drop(state);
            drop(observer);
            return None;
        }
        let id = state.next_id;
        state.next_id += 1;
        state.by_type.entry(event_type).or_default().insert(id, observer);
        // Under the lock, so concurrent adds of different types cannot lose each other's insert.
        if !self.observes(event_type) {
            let mut observed = HashSet::clone(&self.observed.load());
            observed.insert(event_type);
            self.observed.store(Arc::new(observed));
        }
        Some(id)
    }

    pub(crate) fn remove(&self, event_type: TypeId, id: u64) {
        let mut state = self.lock();
        let Some(observers) = state.by_type.get_mut(&event_type) else { return };
        let removed = observers.remove(&id);
        if observers.is_empty() {
            state.by_type.remove(&event_type);
        }
        drop(state);
        drop(removed);
    }

    /// Hand the event to every observer of its type. Called after middleware, before any listener runs. Each
    /// `next()` waiter takes exactly one event (the first publish to reach it removes it); sinks stay registered.
    pub(crate) fn wake(&self, event_type: TypeId, event: &EventType) {
        if !self.observes(event_type) {
            return;
        }
        let mut state = self.lock();
        let Some(observers) = state.by_type.get_mut(&event_type) else { return };
        let once: Vec<_> = observers
            .extract_if(|_, observer| matches!(observer, Observer::Once(_)))
            .map(|(_, o)| o)
            .collect();
        for observer in observers.values() {
            if let Observer::Sink(sink) = observer {
                sink.0.push(event);
            }
        }
        if observers.is_empty() {
            state.by_type.remove(&event_type);
        }
        drop(state);
        for observer in once {
            if let Observer::Once(tx) = observer {
                // The future may have been dropped already; its unregister finds nothing.
                let _ = tx.send(Arc::clone(event));
            }
        }
    }

    /// Drop every observer (shutdown): pending `next()` futures then resolve to `Stopped`, streams end.
    pub(crate) fn clear(&self) {
        let mut state = self.lock();
        let all = std::mem::take(&mut state.by_type);
        self.observed.store(Arc::default());
        drop(state);
        drop(all);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        let state = self.lock();
        let types: HashSet<TypeId> = state.by_type.keys().copied().collect();
        let observed: &HashSet<TypeId> = &self.observed.load();
        assert!(types.is_subset(observed), "every type in the map is in the observed set");
        state.by_type.values().map(HashMap::len).sum()
    }
}

#[cfg(all(test, jaeb_loom))]
mod loom_tests;
