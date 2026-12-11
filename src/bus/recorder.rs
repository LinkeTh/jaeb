use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use crate::registry::waiters::Sink;
use crate::types::Event;

use super::EventBus;
use super::stream::Registration;

impl EventBus {
    /// Record every event of type `E` published from now on, for assertions in tests (feature `testing`).
    ///
    /// ```
    /// use std::time::Duration;
    /// use jaeb::EventBus;
    ///
    /// struct OrderPlaced { id: u64 }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let bus = EventBus::builder().build()?;
    /// let orders = bus.record::<OrderPlaced>();
    /// bus.publish(OrderPlaced { id: 42 }).await?;
    /// orders.wait_for(1, Duration::from_secs(1)).await?;
    /// assert_eq!(orders.events()[0].id, 42);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Like [`stream`](Self::stream), the recorder is registered **when this is called**, sees only events
    /// that pass middleware (before any listener runs), and is hidden from [`stats`](Self::stats), but its
    /// buffer is unbounded: it never drops an event. It stops recording on shutdown or when every
    /// [`EventBus`] handle is dropped; what it recorded stays readable. On an already stopped bus, or for a
    /// reference or `Arc`/`Box` wrapper event type (WARN `stream.rejected`), it records nothing. Dropping it unregisters it.
    pub fn record<E: Event>(&self) -> Recorder<E> {
        let (sink, registration) = self.register_sink::<E>(None);
        Recorder {
            sink,
            _registration: registration,
            _event: PhantomData,
        }
    }
}

/// Events of type `E` recorded by [`EventBus::record`] (feature `testing`).
pub struct Recorder<E> {
    sink: Arc<Sink>,
    _registration: Option<Registration>,
    _event: PhantomData<fn() -> E>,
}

impl<E: Event> Recorder<E> {
    /// The events recorded so far, oldest first.
    pub fn events(&self) -> Vec<Arc<E>> {
        self.sink.lock().events.iter().map(downcast).collect()
    }

    /// The most recent recorded event.
    pub fn last(&self) -> Option<Arc<E>> {
        self.sink.lock().events.back().map(downcast)
    }

    /// Number of recorded events.
    pub fn len(&self) -> usize {
        self.sink.lock().events.len()
    }

    /// `true` if nothing was recorded (since the last [`clear`](Self::clear)).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Forget the events recorded so far; recording goes on.
    pub fn clear(&self) {
        self.sink.lock().events.clear();
    }

    /// Wait until at least `n` events are recorded, then return them all (as [`events`](Self::events)).
    ///
    /// # Errors
    ///
    /// [`WaitTimeout`] if fewer than `n` events were recorded within `timeout`, or the bus stopped first.
    pub async fn wait_for(&self, n: usize, timeout: Duration) -> Result<Vec<Arc<E>>, WaitTimeout> {
        let wait = async {
            loop {
                let notified = self.sink.notify.notified();
                tokio::pin!(notified);
                // Enabled before checking, so a push between the check and the await is not missed.
                notified.as_mut().enable();
                {
                    let state = self.sink.lock();
                    if state.events.len() >= n || state.closed {
                        return;
                    }
                }
                notified.await;
            }
        };
        let _ = tokio::time::timeout(timeout, wait).await;
        let events = self.events();
        if events.len() >= n {
            Ok(events)
        } else {
            Err(WaitTimeout {
                expected: n,
                got: events.len(),
            })
        }
    }
}

fn downcast<E: Event>(event: &crate::registry::EventType) -> Arc<E> {
    Arc::clone(event).downcast::<E>().expect("recorder registered for this event type")
}

impl<E> fmt::Debug for Recorder<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.sink.lock();
        f.debug_struct("Recorder")
            .field("event", &std::any::type_name::<E>())
            .field("recorded", &state.events.len())
            .field("closed", &state.closed)
            .finish()
    }
}

/// [`Recorder::wait_for`] gave up: only `got` of the `expected` events were recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WaitTimeout {
    /// Events waited for.
    pub expected: usize,
    /// Events recorded when the wait ended.
    pub got: usize,
}

impl fmt::Display for WaitTimeout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "timed out waiting for {} recorded events, got {}", self.expected, self.got)
    }
}

impl std::error::Error for WaitTimeout {}
