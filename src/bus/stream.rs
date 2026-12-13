use std::any::TypeId;
use std::fmt;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_util::stream::{FusedStream, Stream};
use tracing::warn;

use crate::registry::waiters::{Observer, Sink, SinkHandle};
use crate::types::Event;

use super::{EventBus, WeakEventBus};

impl EventBus {
    /// Default buffer size of [`stream`](Self::stream).
    pub const DEFAULT_STREAM_CAPACITY: usize = 1024;

    /// Every event of type `E` published from now on, as a [`Stream`] with a buffer of
    /// [`DEFAULT_STREAM_CAPACITY`](Self::DEFAULT_STREAM_CAPACITY) events. See [`stream_with_capacity`](Self::stream_with_capacity).
    pub fn stream<E: Event>(&self) -> EventStream<E> {
        self.stream_with_capacity(Self::DEFAULT_STREAM_CAPACITY)
    }

    /// Every event of type `E` published from now on, as a [`Stream`] of `Result<Arc<E>, Lagged>`.
    ///
    /// Like [`next`](Self::next), the stream is registered **when this is called**, sees only events that pass
    /// middleware, gets each event before every regular listener of `E`, is not counted in
    /// [`stats`](Self::stats) and needs no `E: Clone`. `stream::<DeadLetter>()` works too.
    ///
    /// ```
    /// use futures_util::StreamExt;
    /// use jaeb::EventBus;
    ///
    /// struct OrderPlaced { id: u64 }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), jaeb::EventBusError> {
    /// let bus = EventBus::builder().build()?;
    /// let mut orders = bus.stream::<OrderPlaced>();
    /// bus.publish(OrderPlaced { id: 1 }).await?;
    /// bus.publish(OrderPlaced { id: 2 }).await?;
    /// assert_eq!(orders.next().await.unwrap().unwrap().id, 1);
    /// assert_eq!(orders.next().await.unwrap().unwrap().id, 2);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Publishers never wait for a stream: it buffers up to `capacity` unread events, and when full drops the
    /// oldest. The next item is then `Err(Lagged { missed })` with the number of dropped events, followed by
    /// the events still buffered.
    ///
    /// The stream ends (`None`) after its buffered events once the bus is shut down (at the end of the
    /// shutdown drain, so follow-ups published by in-flight work are still seen) or every [`EventBus`]
    /// handle is dropped. It ends immediately if the bus was already shut down, or if `E` is a reference
    /// type (`&X`) or an `Arc<X>` / `Box<X>` (logged as a WARN `stream.rejected`; stream `X`). Dropping it unregisters it.
    ///
    /// # Panics
    ///
    /// If `capacity` is zero.
    pub fn stream_with_capacity<E: Event>(&self, capacity: usize) -> EventStream<E> {
        assert!(capacity > 0, "stream capacity must be greater than zero");
        let (sink, registration) = self.register_sink::<E>(Some(capacity));
        EventStream {
            sink,
            _registration: registration,
            _event: PhantomData,
        }
    }

    /// Register a sink for `E`. On a stopped bus or a rejected (reference, `Arc`/`Box`) event type the returned sink is already closed.
    pub(super) fn register_sink<E: Event>(&self, capacity: Option<usize>) -> (Arc<Sink>, Option<Registration>) {
        let sink = Sink::new(capacity, std::any::type_name::<E>());
        if let Err(err) = super::subscribe::reject_unsupported_event_type::<E>() {
            warn!(error = %err, "stream.rejected");
            sink.close();
            return (sink, None);
        }
        let observer = Observer::Sink(SinkHandle(Arc::clone(&sink)));
        let registration = self
            .inner
            .waiters
            .add(TypeId::of::<E>(), observer, || self.inner.is_stopped())
            .map(|id| Registration(self.downgrade(), TypeId::of::<E>(), id));
        (sink, registration)
    }
}

/// A registered sink; unregisters it on drop. Weak: the bus owns the sink handle, so dropping the bus closes it.
pub(super) struct Registration(WeakEventBus, TypeId, u64);

impl Drop for Registration {
    fn drop(&mut self) {
        if let Ok(bus) = self.0.upgrade() {
            bus.inner.waiters.remove(self.1, self.2);
        }
    }
}

/// The stream fell behind: `missed` events were dropped from its full buffer. Returned by [`EventStream`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Lagged {
    /// Number of events dropped since the previous item.
    pub missed: u64,
}

impl fmt::Display for Lagged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "event stream lagged behind: {} events missed", self.missed)
    }
}

impl std::error::Error for Lagged {}

/// Stream returned by [`EventBus::stream`]: every event of type `E` published after it was created.
///
/// Registered when created; dropping it unregisters it.
#[must_use = "events are only observed by polling the stream; dropping it unregisters it"]
pub struct EventStream<E> {
    sink: Arc<Sink>,
    _registration: Option<Registration>,
    _event: PhantomData<fn() -> E>,
}

impl<E: Event> Stream for EventStream<E> {
    type Item = Result<Arc<E>, Lagged>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut state = self.sink.lock();
        if state.missed > 0 {
            let missed = std::mem::take(&mut state.missed);
            return Poll::Ready(Some(Err(Lagged { missed })));
        }
        if let Some(event) = state.events.pop_front() {
            return Poll::Ready(Some(Ok(event.downcast::<E>().expect("sink registered for this event type"))));
        }
        if state.closed {
            return Poll::Ready(None);
        }
        state.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl<E: Event> FusedStream for EventStream<E> {
    fn is_terminated(&self) -> bool {
        let state = self.sink.lock();
        state.closed && state.events.is_empty() && state.missed == 0
    }
}

impl<E> fmt::Debug for EventStream<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.sink.lock();
        f.debug_struct("EventStream")
            .field("event", &std::any::type_name::<E>())
            .field("buffered", &state.events.len())
            .field("closed", &state.closed)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::EventBus;

    struct Ping;

    #[tokio::test]
    async fn dropping_the_stream_unregisters_it() {
        let bus = EventBus::builder().build().expect("build bus");
        let stream = bus.stream::<Ping>();
        assert_eq!(bus.inner.waiters.len(), 1, "stream registered on call");
        assert!(
            !bus.inner.waiters.observes(std::any::TypeId::of::<u8>()),
            "other types keep the lock-free fast path"
        );
        assert!(bus.inner.snapshot.load().by_type.is_empty(), "stream never touches the snapshot");
        bus.publish(Ping).await.expect("publish");
        assert_eq!(bus.inner.waiters.len(), 1, "a stream stays registered after an event");
        drop(stream);
        assert!(
            bus.inner.waiters.observes(std::any::TypeId::of::<Ping>()),
            "observed types stay marked until shutdown"
        );
    }
}
