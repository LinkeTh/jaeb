use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::error::HandlerResult;
use crate::middleware::MiddlewareDecision;
use crate::types::{SubscriptionId, SubscriptionPolicy};

pub(crate) type EventType = Arc<dyn Any + Send + Sync>;
pub(crate) type HandlerFuture = Pin<Box<dyn Future<Output = HandlerResult> + Send>>;
pub(crate) type MiddlewareFuture = Pin<Box<dyn Future<Output = MiddlewareDecision> + Send>>;

pub(crate) type ErasedAsyncMiddleware = Arc<dyn Fn(&'static str, EventType) -> MiddlewareFuture + Send + Sync>;
pub(crate) type ErasedSyncMiddleware = Arc<dyn Fn(&'static str, &(dyn Any + Send + Sync)) -> MiddlewareDecision + Send + Sync>;

#[derive(Clone)]
pub(crate) enum ErasedMiddleware {
    Async(ErasedAsyncMiddleware),
    Sync(ErasedSyncMiddleware),
}

pub(crate) type ErasedAsyncHandlerFn = Arc<dyn Fn(EventType) -> HandlerFuture + Send + Sync + 'static>;
pub(crate) type ErasedSyncHandlerFn = Arc<dyn Fn(&(dyn Any + Send + Sync)) -> HandlerResult + Send + Sync + 'static>;

#[derive(Clone)]
pub(crate) enum ListenerKind {
    Async(ErasedAsyncHandlerFn),
    Sync(ErasedSyncHandlerFn),
}

#[derive(Clone)]
pub(crate) struct ListenerEntry {
    pub id: SubscriptionId,
    pub kind: ListenerKind,
    pub subscription_policy: SubscriptionPolicy,
    pub name: Option<&'static str>,
    /// Per-listener `max_concurrent` slots (async listeners only); a full semaphore drops the event.
    pub limit: Option<Arc<tokio::sync::Semaphore>>,
    /// `handler` metric label: the name, or `listener #N` when unnamed. Built once at subscribe time.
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
    /// Sync and async listeners in one list, ordered by [`listener_sort_key`].
    pub listeners: Box<[ListenerEntry]>,
    pub middlewares: Box<[TypedMiddlewareSlot]>,
}

/// Dispatch order: `order` ascending (Spring `@Order`), ties by registration (subscription id) order.
pub(crate) fn listener_sort_key(listener: &ListenerEntry) -> (i32, u64) {
    (listener.subscription_policy.order, listener.id.as_u64())
}

#[derive(Default)]
pub(crate) struct RegistrySnapshot {
    pub by_type: HashMap<TypeId, Arc<TypeSlot>>,
    pub global_middlewares: Box<[(SubscriptionId, ErasedMiddleware)]>,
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

pub(crate) struct DispatchContext<'a> {
    pub bus: &'a crate::bus::EventBus,
    /// When the `trace` feature is enabled, this captures the caller's tracing
    /// span at publish time so enqueued async handler work inherits the correct
    /// parent context automatically.
    #[cfg(feature = "trace")]
    pub parent_span: tracing::Span,
}
