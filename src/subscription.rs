use std::fmt;
#[cfg(feature = "trace")]
use tracing::trace;

use crate::bus::{EventBus, WeakEventBus};
use crate::error::EventBusError;
use crate::types::SubscriptionId;

/// Handle representing an active listener or middleware registration.
///
/// Returned by the `subscribe_*` and `add_*middleware*` methods on
/// [`EventBus`]. The listener remains registered as long as the bus is
/// running — dropping a `Subscription` does **not** unsubscribe it.
///
/// It holds only a weak bus reference, so a listener may store its own
/// `Subscription` without keeping the bus alive once every [`EventBus`] is dropped.
///
/// To automatically unsubscribe when a scope exits, convert this into a
/// [`SubscriptionGuard`] with [`into_guard`](Self::into_guard).
///
/// # Cloning
///
/// `Subscription` is `Clone`. All clones refer to the same underlying
/// registration; calling [`unsubscribe`](Self::unsubscribe) on any clone
/// removes the listener.
#[derive(Clone)]
pub struct Subscription {
    id: SubscriptionId,
    name: Option<&'static str>,
    bus: WeakEventBus,
}

impl Subscription {
    pub(crate) fn new(id: SubscriptionId, name: Option<&'static str>, bus: &EventBus) -> Self {
        Self {
            id,
            name,
            bus: bus.downgrade(),
        }
    }

    /// Return the unique [`SubscriptionId`] for this registration.
    ///
    /// The id can be passed to [`EventBus::unsubscribe`] to remove the
    /// listener without consuming this handle.
    pub const fn id(&self) -> SubscriptionId {
        self.id
    }

    /// Return the listener name, if one was provided by the handler.
    ///
    /// Named handlers expose their name through this getter, making it
    /// possible to identify a subscription without querying
    /// [`EventBus::stats`].  Middleware subscriptions always return `None`.
    pub const fn name(&self) -> Option<&'static str> {
        self.name
    }

    /// Remove this listener from the bus.
    ///
    /// Returns `Ok(true)` if the listener was found and removed, `Ok(false)` if
    /// it was already removed, or [`EventBusError::Stopped`] if the bus has shut down
    /// or every [`EventBus`] handle was dropped.
    pub fn unsubscribe(self) -> Result<bool, EventBusError> {
        self.bus.upgrade().map_err(|_| EventBusError::Stopped)?.unsubscribe(self.id)
    }

    /// Convert this subscription into a guard that automatically unsubscribes
    /// when dropped.
    ///
    /// The guard unsubscribes synchronously in its [`Drop`] impl, so no
    /// `.await` or Tokio runtime is needed. If the bus has already shut down
    /// (or every [`EventBus`] handle was dropped) the unsubscribe is silently skipped.
    ///
    /// # Examples
    ///
    /// ```
    /// use jaeb::{EventBus, SyncEventHandler, HandlerResult};
    ///
    /// struct Evt;
    ///
    /// struct H;
    /// impl SyncEventHandler<Evt> for H {
    ///     fn handle(&self, _: &Evt, _bus: &EventBus) -> HandlerResult { Ok(()) }
    /// }
    ///
    /// # #[tokio::main] async fn main() {
    /// let bus = EventBus::builder().build().expect("valid config");
    /// {
    ///     let _guard = bus.subscribe::<Evt, _, _>(H).unwrap().into_guard();
    ///     // listener is active inside this scope
    /// }
    /// // guard dropped → listener automatically unsubscribed
    /// bus.shutdown().await.unwrap();
    /// # }
    /// ```
    pub fn into_guard(self) -> SubscriptionGuard {
        SubscriptionGuard::new(self.id, self.name, self.bus)
    }
}

impl fmt::Debug for Subscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subscription").field("id", &self.id).field("name", &self.name).finish()
    }
}

/// RAII guard that automatically unsubscribes a listener when dropped.
///
/// Created via [`Subscription::into_guard`]. The unsubscribe runs synchronously
/// in `Drop` under a brief, non-async registry lock, so it works with or
/// without a Tokio runtime.
///
/// Cloning a `SubscriptionGuard` is intentionally **not** supported — each
/// guard owns exactly one unsubscribe action.
#[must_use = "dropping the SubscriptionGuard immediately will unsubscribe the listener"]
pub struct SubscriptionGuard {
    /// `None` after the guard has been explicitly disarmed or the unsubscribe
    /// has already been sent (double-drop safety).
    inner: Option<GuardInner>,
}

struct GuardInner {
    subscription_id: SubscriptionId,
    name: Option<&'static str>,
    bus: WeakEventBus,
}

impl SubscriptionGuard {
    fn new(subscription_id: SubscriptionId, name: Option<&'static str>, bus: WeakEventBus) -> Self {
        Self {
            inner: Some(GuardInner { subscription_id, name, bus }),
        }
    }

    /// Return the subscription ID this guard manages.
    pub fn id(&self) -> Option<SubscriptionId> {
        self.inner.as_ref().map(|i| i.subscription_id)
    }

    /// Return the listener name, if one was provided by the handler.
    ///
    /// Returns `None` when the guard has been disarmed or the handler was
    /// unnamed.
    pub fn name(&self) -> Option<&'static str> {
        self.inner.as_ref().and_then(|i| i.name)
    }

    /// Disarm the guard without unsubscribing.
    ///
    /// After calling this the listener remains registered and the guard's
    /// `Drop` will be a no-op.
    pub fn disarm(&mut self) {
        self.inner.take();
    }
}

impl Drop for SubscriptionGuard {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            #[cfg(feature = "trace")]
            trace!(subscription_id = %inner.subscription_id, "subscription_guard.drop.unsubscribe");
            if let Ok(bus) = inner.bus.upgrade() {
                let _ = bus.unsubscribe(inner.subscription_id);
            }
        }
    }
}

impl fmt::Debug for SubscriptionGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriptionGuard")
            .field("id", &self.inner.as_ref().map(|i| i.subscription_id))
            .field("name", &self.inner.as_ref().and_then(|i| i.name))
            .finish()
    }
}
