use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::error::HandlerResult;
use crate::middleware::{MiddlewareDecision, PublishOutcome};
use crate::types::{SubscriptionId, SubscriptionPolicy};

pub(crate) type EventType = Arc<dyn Any + Send + Sync>;
pub(crate) type HandlerFuture = Pin<Box<dyn Future<Output = HandlerResult> + Send>>;
pub(crate) type MiddlewareFuture = Pin<Box<dyn Future<Output = MiddlewareDecision> + Send>>;

pub(crate) type ErasedAsyncMiddleware = Arc<dyn Fn(&'static str, EventType) -> MiddlewareFuture + Send + Sync>;
pub(crate) type ErasedSyncMiddleware = Arc<dyn Fn(&'static str, &EventType) -> MiddlewareDecision + Send + Sync>;

/// The middleware's `after` hook; built once at registration, so a default no-op costs one call per publish, no allocation.
pub(crate) type ErasedAfterFn = Arc<dyn Fn(&'static str, &EventType, &PublishOutcome<'_>) + Send + Sync>;

#[derive(Clone)]
pub(crate) enum ErasedProcess {
    Async(ErasedAsyncMiddleware),
    Sync(ErasedSyncMiddleware),
}

#[derive(Clone)]
pub(crate) struct ErasedMiddleware {
    pub process: ErasedProcess,
    pub after: ErasedAfterFn,
}

pub(crate) type ErasedAsyncHandlerFn = Arc<dyn Fn(EventType) -> HandlerFuture + Send + Sync + 'static>;
/// Gets the dispatching bus (the one it subscribed on), so a call needs no upgrade of a weak handle.
pub(crate) type ErasedSyncHandlerFn = Arc<dyn Fn(&(dyn Any + Send + Sync), &crate::bus::EventBus) -> HandlerResult + Send + Sync + 'static>;
/// The handler's `condition` (`EventHandler::condition` / `SyncEventHandler::condition`): `false` skips the event.
pub(crate) type ErasedConditionFn = Arc<dyn Fn(&(dyn Any + Send + Sync)) -> bool + Send + Sync + 'static>;

#[derive(Clone)]
pub(crate) enum ListenerKind {
    Async(ErasedAsyncHandlerFn),
    Sync(ErasedSyncHandlerFn),
}

#[derive(Clone)]
pub(crate) struct ListenerEntry {
    pub id: SubscriptionId,
    pub kind: ListenerKind,
    pub condition: ErasedConditionFn,
    pub subscription_policy: SubscriptionPolicy,
    pub name: Option<&'static str>,
    /// Per-listener `max_concurrent` slots (async listeners only); a full semaphore waits or drops the event, per `when_full`.
    pub limit: Option<Arc<tokio::sync::Semaphore>>,
    /// A [`subscribe_all`](crate::EventBus::subscribe_all) listener: its erased fns take an `AnyEvent`, which
    /// dispatch wraps around the event (see `handler_event`).
    pub wildcard: bool,
    /// `handler` metric label: the name, or `unnamed`. Built once at subscribe time.
    #[cfg(feature = "metrics")]
    pub metrics_label: metrics::SharedString,
}

#[derive(Clone)]
pub(crate) struct TypedMiddlewareSlot {
    pub id: SubscriptionId,
    pub middleware: ErasedMiddleware,
}

#[derive(Clone, Default)]
pub(crate) struct TypeSlot {
    /// Sync and async listeners in one list, ordered by [`listener_sort_key`]. Shared with the mutable registry,
    /// so a rebuild costs one refcount per listener, and an async task one for its entry.
    pub listeners: Box<[Arc<ListenerEntry>]>,
    pub middlewares: Box<[TypedMiddlewareSlot]>,
}

/// Dispatch order: `order` ascending (Spring `@Order`), ties by registration (subscription id) order.
pub(crate) fn listener_sort_key(listener: &ListenerEntry) -> (i32, u64) {
    (listener.subscription_policy.order, listener.id.as_u64())
}

/// Hashes a [`TypeId`], which is already a hash: its 64-bit write is used as is (SipHash costs more than the rest of
/// an empty publish).
#[derive(Default)]
pub(crate) struct TypeIdHasher(u64);

impl std::hash::Hasher for TypeIdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write_u64(&mut self, n: u64) {
        self.0 ^= n;
    }

    /// Not used by `TypeId` today; a fallback in case its `Hash` impl changes.
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }
}

pub(crate) type TypeIdMap<V> = HashMap<TypeId, V, std::hash::BuildHasherDefault<TypeIdHasher>>;

#[derive(Default)]
pub(crate) struct RegistrySnapshot {
    pub by_type: TypeIdMap<Arc<TypeSlot>>,
    pub global_middlewares: Box<[(SubscriptionId, ErasedMiddleware)]>,
    /// Wildcard listeners only, for event types without a slot (slots already have them merged in).
    pub wildcards: Option<Arc<TypeSlot>>,
}

impl RegistrySnapshot {
    /// The slot publishes of `event_type` dispatch to. Wildcards never see `DeadLetter`.
    pub(crate) fn slot_for(&self, event_type: TypeId) -> Option<&Arc<TypeSlot>> {
        self.by_type
            .get(&event_type)
            .or_else(|| self.wildcards.as_ref().filter(|_| event_type != TypeId::of::<crate::DeadLetter>()))
    }
}

pub(crate) struct ListenerFailure {
    pub event_name: &'static str,
    pub subscription_id: SubscriptionId,
    pub attempts: usize,
    pub error: Arc<dyn std::error::Error + Send + Sync + 'static>,
    pub dead_letter: bool,
    pub event: EventType,
    pub handler_name: Option<&'static str>,
    /// Retries were cut short (`NonRetryable`, a `retry_if` rejection, a panic) rather than exhausted.
    pub permanent: bool,
    /// The error was wrapped in `NonRetryable` (by the handler, or internally for a panic).
    pub non_retryable: bool,
    #[cfg(feature = "metrics")]
    pub metrics_label: metrics::SharedString,
}

impl ListenerFailure {
    /// The public view of this failure, as returned in `HandlerFailed` / `AsyncHandlersFailed`.
    pub fn to_public(&self) -> crate::error::HandlerFailure {
        crate::error::HandlerFailure {
            event_name: self.event_name,
            subscription_id: self.subscription_id,
            handler_name: self.handler_name,
            attempts: self.attempts,
            error: Arc::clone(&self.error),
            permanent: self.permanent,
        }
    }
}

/// Collects the outcome of the async listener tasks one [`publish_and_wait`](crate::EventBus::publish_and_wait) spawns.
/// Each task holds a sender clone and reports `(spawn index, failure or None)` once done (dead letter included); a task
/// aborted by a shutdown timeout reports nothing, so the waiter sees fewer reports than `spawned`.
pub(crate) struct AsyncWaiter {
    pub tx: tokio::sync::mpsc::UnboundedSender<AsyncOutcome>,
    pub spawned: std::sync::atomic::AtomicUsize,
}

pub(crate) type AsyncOutcome = (usize, Option<crate::error::HandlerFailure>);

pub(crate) struct DispatchContext<'a> {
    pub bus: &'a crate::bus::EventBus,
    /// Set only by `publish_and_wait`; plain `publish` pays one `None` check per async listener.
    pub waiter: Option<&'a AsyncWaiter>,
    /// When the `trace` feature is enabled, this captures the caller's tracing
    /// span at publish time so enqueued async handler work inherits the correct
    /// parent context automatically.
    #[cfg(feature = "trace")]
    pub parent_span: tracing::Span,
}
