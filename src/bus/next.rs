use std::any::TypeId;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use tokio::sync::oneshot;

use crate::error::EventBusError;
use crate::registry::EventType;
use crate::registry::waiters::Observer;
use crate::types::Event;

use super::{EventBus, WeakEventBus};

impl EventBus {
    /// Wait for the next event of type `E`.
    ///
    /// The waiter is registered **when `next` is called**, not when the future is first polled, so an
    /// event published after this call is never missed, even if the future is awaited only later:
    ///
    /// ```
    /// use jaeb::EventBus;
    ///
    /// #[derive(Debug, PartialEq)]
    /// struct OrderPlaced { id: u64 }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), jaeb::EventBusError> {
    /// let bus = EventBus::builder().build()?;
    /// let placed = bus.next::<OrderPlaced>();
    /// bus.publish(OrderPlaced { id: 7 }).await?;
    /// assert_eq!(*placed.await?, OrderPlaced { id: 7 });
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The future behaves like a one-shot listener: it sees only events that pass middleware, and it
    /// receives the event before every regular listener of `E` (whatever their `order`), so a failing
    /// sync listener cannot hide it. It takes exactly one event: several pending futures each get the
    /// first event published after they were created, and later events are left alone. It is not a
    /// listener otherwise: it is not counted in [`stats`](Self::stats), and has no policy, metrics or
    /// failure logging. `next::<DeadLetter>()` works too and sees the dead letters the bus delivers.
    ///
    /// Dropping the future unregisters it. Wrap it in [`tokio::time::timeout`] to bound the wait.
    ///
    /// # Errors
    ///
    /// The future resolves to:
    /// - [`EventBusError::Stopped`] if the bus was already shut down when `next` was called, or is shut
    ///   down (or every [`EventBus`] handle is dropped) before an event arrives. Follow-up events
    ///   published by in-flight work during the shutdown drain are still delivered.
    /// - [`EventBusError::UnsupportedEventType`] if `E` is a reference type (`&X`), an `Arc<X>` / `Box<X>` or
    ///   [`AnyEvent`](crate::AnyEvent): wait for `X`.
    pub fn next<E: Event>(&self) -> NextEvent<E> {
        let (tx, rx) = oneshot::channel();
        let registered = super::subscribe::reject_unsupported_event_type::<E>().and_then(|()| {
            self.inner
                .waiters
                .add(TypeId::of::<E>(), Observer::Once(tx), || self.inner.is_stopped())
                .ok_or(EventBusError::Stopped)
        });
        match registered {
            Ok(id) => NextEvent {
                error: None,
                rx: Some(rx),
                registration: Some((self.downgrade(), TypeId::of::<E>(), id)),
                _event: PhantomData,
            },
            Err(err) => NextEvent {
                error: Some(err),
                rx: None,
                registration: None,
                _event: PhantomData,
            },
        }
    }
}

/// Future returned by [`EventBus::next`]: resolves to the next event of type `E`.
///
/// Registered when created; dropping it unregisters it.
#[must_use = "the event is only observed by awaiting the future; dropping it unregisters the waiter"]
pub struct NextEvent<E> {
    error: Option<EventBusError>,
    rx: Option<oneshot::Receiver<EventType>>,
    /// Weak: the bus owns the sender, so clearing it (shutdown, bus dropped) ends the wait.
    registration: Option<(WeakEventBus, TypeId, u64)>,
    _event: PhantomData<fn() -> E>,
}

impl<E> NextEvent<E> {
    fn unregister(&mut self) {
        if let Some((bus, event_type, id)) = self.registration.take()
            && let Ok(bus) = bus.upgrade()
        {
            bus.inner.waiters.remove(event_type, id);
        }
    }
}

impl<E: Event> Future for NextEvent<E> {
    type Output = Result<Arc<E>, EventBusError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if let Some(err) = this.error.take() {
            return Poll::Ready(Err(err));
        }
        let rx = this.rx.as_mut().expect("NextEvent polled after completion");
        let received = ready!(Pin::new(rx).poll(cx));
        this.rx = None;
        this.unregister();
        // The sender is dropped without a value only when shutdown cleared the waiters or the bus was dropped.
        Poll::Ready(match received {
            Ok(event) => Ok(event.downcast::<E>().expect("waiter registered for this event type")),
            Err(_) => Err(EventBusError::Stopped),
        })
    }
}

impl<E> Drop for NextEvent<E> {
    fn drop(&mut self) {
        self.unregister();
    }
}

impl<E> fmt::Debug for NextEvent<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NextEvent")
            .field("event", &std::any::type_name::<E>())
            .field("pending", &self.rx.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::EventBus;

    struct Ping;

    #[tokio::test]
    async fn waiter_is_kept_outside_the_snapshot_and_removed() {
        let bus = EventBus::builder().build().expect("build bus");
        let pending = bus.next::<Ping>();
        assert_eq!(bus.inner.waiters.len(), 1, "waiter registered on call");
        assert!(bus.inner.snapshot.load().by_type.is_empty(), "waiter never touches the snapshot");
        drop(pending);
        assert_eq!(bus.inner.waiters.len(), 0, "dropped waiter unregistered");

        let resolved = bus.next::<Ping>();
        bus.publish(Ping).await.expect("publish");
        assert_eq!(bus.inner.waiters.len(), 0, "woken waiter removed by the publish");
        resolved.await.expect("next");
        assert!(
            bus.inner.waiters.observes(std::any::TypeId::of::<Ping>()),
            "observed types stay marked until shutdown"
        );
    }
}
