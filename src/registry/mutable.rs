use std::any::TypeId;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::types::{ErasedMiddleware, ListenerEntry, ListenerKind, RegistrySnapshot, TypeSlot, TypedMiddlewareSlot, listener_sort_key};
use crate::types::{HandlerInfo, SubscriptionId, SubscriptionPolicy};

struct MutableTypeSlot {
    event_name: &'static str,
    /// Kept in dispatch order (see [`listener_sort_key`]) so a rebuild never re-sorts.
    listeners: Vec<ListenerEntry>,
    middlewares: Vec<TypedMiddlewareSlot>,
    /// Immutable view handed to snapshots; rebuilt only when this slot changes.
    cached: Arc<TypeSlot>,
}

impl MutableTypeSlot {
    fn rebuild(&mut self) {
        self.cached = Arc::new(TypeSlot {
            listeners: self.listeners.as_slice().into(),
            middlewares: self.middlewares.clone().into(),
        });
    }
}

enum IndexEntry {
    Listener(TypeId),
    TypedMiddleware(TypeId),
    GlobalMiddleware,
}

pub(crate) struct MutableRegistry {
    slots: HashMap<TypeId, MutableTypeSlot>,
    global_middlewares: Vec<(SubscriptionId, ErasedMiddleware)>,
    index: HashMap<SubscriptionId, IndexEntry>,
}

impl MutableRegistry {
    pub(crate) fn new() -> Self {
        Self {
            slots: HashMap::new(),
            global_middlewares: Vec::new(),
            index: HashMap::new(),
        }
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
            slot.rebuild();
        }
    }

    pub(crate) fn add_listener(&mut self, event_type: TypeId, event_name: &'static str, listener: ListenerEntry) {
        self.index.insert(listener.id, IndexEntry::Listener(event_type));
        let listeners = &mut self.ensure_slot(event_type, event_name).listeners;
        let key = listener_sort_key(&listener);
        let at = listeners.partition_point(|l| listener_sort_key(l) < key);
        listeners.insert(at, listener);
        self.rebuild_slot(event_type);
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
        }
    }

    pub(crate) fn stats(&self, in_flight_async: usize, dispatches_in_flight: usize) -> crate::types::BusStats {
        let mut subscriptions_by_event = BTreeMap::new();
        let mut total_subscriptions = 0usize;
        let mut registered_event_types = Vec::new();
        let mut typed_middlewares = BTreeMap::new();

        for slot in self.slots.values() {
            if !slot.middlewares.is_empty() {
                typed_middlewares.insert(slot.event_name, slot.middlewares.len());
            }
            if slot.listeners.is_empty() {
                continue;
            }
            let event_name = slot.event_name;
            registered_event_types.push(event_name);
            // The cached slot holds the listeners in dispatch order.
            let infos: Vec<HandlerInfo> = slot
                .cached
                .listeners
                .iter()
                .map(|l| {
                    let is_async = matches!(l.kind, ListenerKind::Async(_));
                    // Report what applies: sync listeners ignore timeout, max_concurrent and dead_letter; `name` is the effective one.
                    let policy = SubscriptionPolicy {
                        name: l.name,
                        timeout: l.subscription_policy.timeout.filter(|_| is_async),
                        max_concurrent: l.subscription_policy.max_concurrent.filter(|_| is_async),
                        dead_letter: l.subscription_policy.dead_letter && is_async,
                        ..l.subscription_policy
                    };
                    HandlerInfo {
                        subscription_id: l.id,
                        name: l.name,
                        policy,
                        is_async,
                    }
                })
                .collect();
            total_subscriptions += infos.len();
            subscriptions_by_event.insert(event_name, infos);
        }

        registered_event_types.sort_unstable();

        crate::types::BusStats {
            total_subscriptions,
            subscriptions_by_event,
            registered_event_types,
            dispatches_in_flight,
            in_flight_async,
            global_middlewares: self.global_middlewares.len(),
            typed_middlewares,
        }
    }
}
