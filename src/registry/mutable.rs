use std::any::TypeId;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::types::{ErasedMiddleware, ListenerEntry, ListenerKind, RegistrySnapshot, TypeSlot, TypedMiddlewareSlot, listener_sort_key};
use crate::types::{DeadLetter, HandlerInfo, SubscriptionId, SubscriptionPolicy, WhenFull};

struct MutableTypeSlot {
    event_name: &'static str,
    /// Kept in dispatch order (see [`listener_sort_key`]); a rebuild only re-sorts to merge in wildcards.
    listeners: Vec<Arc<ListenerEntry>>,
    middlewares: Vec<TypedMiddlewareSlot>,
    /// Immutable view handed to snapshots; rebuilt only when this slot changes.
    cached: Arc<TypeSlot>,
}

impl MutableTypeSlot {
    /// `wildcards` are merged into the dispatch order (none for `DeadLetter`).
    fn rebuild(&mut self, wildcards: &[Arc<ListenerEntry>]) {
        let listeners: Box<[Arc<ListenerEntry>]> = if wildcards.is_empty() {
            self.listeners.as_slice().into()
        } else {
            let mut all: Vec<Arc<ListenerEntry>> = self.listeners.iter().chain(wildcards).cloned().collect();
            all.sort_by_key(|l| listener_sort_key(l));
            all.into()
        };
        self.cached = Arc::new(TypeSlot {
            listeners,
            middlewares: self.middlewares.clone().into(),
        });
    }
}

/// Wildcard listeners merged into the slot of `event_type`: never into `DeadLetter`'s (no loops).
fn wildcards_for(wildcards: &[Arc<ListenerEntry>], event_type: TypeId) -> &[Arc<ListenerEntry>] {
    if event_type == TypeId::of::<DeadLetter>() { &[] } else { wildcards }
}

/// Insert keeping dispatch order (see [`listener_sort_key`]).
fn insert_sorted(listeners: &mut Vec<Arc<ListenerEntry>>, listener: ListenerEntry) {
    let key = listener_sort_key(&listener);
    let at = listeners.partition_point(|l| listener_sort_key(l) < key);
    listeners.insert(at, Arc::new(listener));
}

/// What [`BusStats`](crate::BusStats) reports for one listener.
fn handler_info(l: &ListenerEntry) -> HandlerInfo {
    let is_async = matches!(l.kind, ListenerKind::Async(_));
    // Report what applies: sync listeners ignore timeout, max_concurrent, when_full and dead_letter; `name` is the effective one.
    let policy = SubscriptionPolicy {
        name: l.name,
        timeout: l.subscription_policy.timeout.filter(|_| is_async),
        max_concurrent: l.subscription_policy.max_concurrent.filter(|_| is_async),
        when_full: if is_async { l.subscription_policy.when_full } else { WhenFull::Wait },
        dead_letter: l.subscription_policy.dead_letter && is_async,
        ..l.subscription_policy
    };
    HandlerInfo {
        subscription_id: l.id,
        name: l.name,
        policy,
        is_async,
    }
}

enum IndexEntry {
    Listener(TypeId),
    Wildcard,
    TypedMiddleware(TypeId),
    GlobalMiddleware,
}

pub(crate) struct MutableRegistry {
    slots: HashMap<TypeId, MutableTypeSlot>,
    global_middlewares: Vec<(SubscriptionId, ErasedMiddleware)>,
    index: HashMap<SubscriptionId, IndexEntry>,
    /// `subscribe_all` listeners in dispatch order; merged into every slot's cached view.
    wildcards: Vec<Arc<ListenerEntry>>,
    /// Wildcards alone, for event types without a slot.
    wildcards_cached: Option<Arc<TypeSlot>>,
    /// Set by [`release_handlers`](Self::release_handlers): the subscriptions [`stats`](Self::stats) keeps reporting.
    released: Option<crate::types::BusStats>,
}

impl MutableRegistry {
    pub(crate) fn new() -> Self {
        Self {
            slots: HashMap::new(),
            global_middlewares: Vec::new(),
            index: HashMap::new(),
            wildcards: Vec::new(),
            wildcards_cached: None,
            released: None,
        }
    }

    /// Empty the registry, keeping only what [`stats`](Self::stats) reports. Returns the old registry so the
    /// caller drops the handlers after unlocking (a handler's drop may re-lock, e.g. a `SubscriptionGuard`).
    pub(crate) fn release_handlers(&mut self) -> MutableRegistry {
        let released = self.stats(0, 0);
        let old = std::mem::replace(self, Self::new());
        self.released = Some(released);
        old
    }

    fn ensure_slot(&mut self, event_type: TypeId, event_name: &'static str) -> &mut MutableTypeSlot {
        self.slots.entry(event_type).or_insert_with(|| MutableTypeSlot {
            event_name,
            listeners: Vec::new(),
            middlewares: Vec::new(),
            cached: Arc::default(),
        })
    }

    /// Rebuild the cached view of one type slot, dropping the slot once it is empty.
    fn rebuild_slot(&mut self, event_type: TypeId) {
        let Some(slot) = self.slots.get_mut(&event_type) else { return };
        if slot.listeners.is_empty() && slot.middlewares.is_empty() {
            self.slots.remove(&event_type);
        } else {
            slot.rebuild(wildcards_for(&self.wildcards, event_type));
        }
    }

    /// Rebuild every slot after the wildcard list changed (a rare operation).
    fn rebuild_wildcards(&mut self) {
        for (event_type, slot) in &mut self.slots {
            slot.rebuild(wildcards_for(&self.wildcards, *event_type));
        }
        self.wildcards_cached = (!self.wildcards.is_empty()).then(|| {
            Arc::new(TypeSlot {
                listeners: self.wildcards.as_slice().into(),
                middlewares: Box::default(),
            })
        });
    }

    pub(crate) fn add_listener(&mut self, event_type: TypeId, event_name: &'static str, listener: ListenerEntry) {
        self.index.insert(listener.id, IndexEntry::Listener(event_type));
        insert_sorted(&mut self.ensure_slot(event_type, event_name).listeners, listener);
        self.rebuild_slot(event_type);
    }

    pub(crate) fn add_wildcard(&mut self, listener: ListenerEntry) {
        self.index.insert(listener.id, IndexEntry::Wildcard);
        insert_sorted(&mut self.wildcards, listener);
        self.rebuild_wildcards();
    }

    pub(crate) fn add_typed_middleware(&mut self, event_type: TypeId, event_name: &'static str, middleware: TypedMiddlewareSlot) {
        self.index.insert(middleware.id, IndexEntry::TypedMiddleware(event_type));
        self.ensure_slot(event_type, event_name).middlewares.push(middleware);
        self.rebuild_slot(event_type);
    }

    pub(crate) fn add_global_middleware(&mut self, id: SubscriptionId, middleware: ErasedMiddleware) {
        self.global_middlewares.push((id, middleware));
        self.index.insert(id, IndexEntry::GlobalMiddleware);
    }

    pub(crate) fn remove_subscription(&mut self, subscription_id: SubscriptionId) -> bool {
        match self.index.remove(&subscription_id) {
            Some(IndexEntry::GlobalMiddleware) => {
                let before = self.global_middlewares.len();
                self.global_middlewares.retain(|(id, _)| *id != subscription_id);
                before != self.global_middlewares.len()
            }
            Some(IndexEntry::Listener(event_type)) => {
                let Some(slot) = self.slots.get_mut(&event_type) else { return false };
                let before = slot.listeners.len();
                slot.listeners.retain(|l| l.id != subscription_id);
                let removed = before != slot.listeners.len();
                self.rebuild_slot(event_type);
                removed
            }
            Some(IndexEntry::Wildcard) => {
                let before = self.wildcards.len();
                self.wildcards.retain(|l| l.id != subscription_id);
                let removed = before != self.wildcards.len();
                self.rebuild_wildcards();
                removed
            }
            Some(IndexEntry::TypedMiddleware(event_type)) => {
                let Some(slot) = self.slots.get_mut(&event_type) else { return false };
                let before = slot.middlewares.len();
                slot.middlewares.retain(|m| m.id != subscription_id);
                let removed = before != slot.middlewares.len();
                self.rebuild_slot(event_type);
                removed
            }
            None => false,
        }
    }

    /// Assemble a snapshot from the cached per-slot views (cheap `Arc` clones, no re-sorting).
    pub(crate) fn snapshot(&self) -> RegistrySnapshot {
        RegistrySnapshot {
            by_type: self.slots.iter().map(|(type_id, slot)| (*type_id, Arc::clone(&slot.cached))).collect(),
            global_middlewares: self.global_middlewares.clone().into(),
            wildcards: self.wildcards_cached.clone(),
        }
    }

    pub(crate) fn stats(&self, in_flight_async: usize, dispatches_in_flight: usize) -> crate::types::BusStats {
        if let Some(released) = &self.released {
            return crate::types::BusStats {
                dispatches_in_flight,
                in_flight_async,
                ..released.clone()
            };
        }
        let mut subscriptions_by_event = BTreeMap::new();
        let mut typed_middlewares = BTreeMap::new();

        for slot in self.slots.values() {
            if !slot.middlewares.is_empty() {
                *typed_middlewares.entry(slot.event_name).or_insert(0) += slot.middlewares.len();
            }
            if slot.listeners.is_empty() {
                continue;
            }
            let event_name = slot.event_name;
            // Kept in dispatch order; wildcards are reported once, separately.
            let infos: Vec<HandlerInfo> = slot.listeners.iter().map(|l| handler_info(l)).collect();
            // `type_name` is not unique (e.g. two versions of one crate): merge rather than overwrite.
            subscriptions_by_event.entry(event_name).or_insert_with(Vec::new).extend(infos);
        }

        crate::types::BusStats {
            subscriptions_by_event,
            dispatches_in_flight,
            in_flight_async,
            global_middlewares: self.global_middlewares.len(),
            typed_middlewares,
            scheduled_pending: 0,
            wildcard_subscriptions: self.wildcards.iter().map(|l| handler_info(l)).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::any::TypeId;

    use super::MutableRegistry;
    use crate::handler::{IntoHandler, SyncMode};
    use crate::types::{SubscriptionId, SubscriptionPolicy};
    use crate::{EventBus, HandlerResult, SyncEventHandler};

    struct A;
    struct B;
    struct Noop;

    impl SyncEventHandler<A> for Noop {
        fn handle(&self, _: &A, _: &EventBus) -> HandlerResult {
            Ok(())
        }
    }

    #[test]
    fn stats_merge_types_sharing_a_type_name() {
        let bus = EventBus::builder().build().expect("build bus");
        let mut registry = MutableRegistry::new();
        for (id, event_type) in [(1, TypeId::of::<A>()), (2, TypeId::of::<B>())] {
            let listener =
                IntoHandler::<A, SyncMode>::into_handler(Noop, SubscriptionId::listener(id), SubscriptionPolicy::default(), bus.downgrade());
            // Two distinct types reported under one name, as two versions of one crate would be.
            registry.add_listener(event_type, "dup::Event", listener);
        }
        let stats = registry.stats(0, 0);
        assert_eq!(stats.total_subscriptions(), 2);
        assert_eq!(stats.subscriptions_by_event["dup::Event"].len(), 2, "merged, not overwritten");
        assert_eq!(
            stats.subscriptions_by_event.keys().copied().collect::<Vec<_>>(),
            ["dup::Event"],
            "listed once"
        );
    }
}
