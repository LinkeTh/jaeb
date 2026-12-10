use std::time::Duration;

use crate::deps::Deps;
use crate::error::{ConfigError, EventBusError};
use crate::handler::{DeadLetterDescriptor, HandlerDescriptor};
use crate::middleware::{Middleware, SyncMiddleware, TypedMiddleware, TypedSyncMiddleware};
use crate::types::{BusConfig, Event, SubscriptionPolicy};

use super::EventBus;

/// Builder for constructing an [`EventBus`] with custom configuration and
/// pre-registered handlers.
///
/// Obtain an instance via [`EventBus::builder()`]. All settings have sensible
/// defaults (see individual methods), so calling [`build`](Self::build) on a
/// freshly created builder is valid and yields a ready-to-use bus.
///
/// # Handler registration
///
/// Use [`handler`](Self::handler) and [`dead_letter`](Self::dead_letter) to
/// register handlers that will be subscribed automatically during
/// [`build`](Self::build). Dependencies required by those handlers are supplied
/// via [`deps`](Self::deps).
///
/// Middleware added with [`middleware`](Self::middleware) and its siblings is
/// installed first, so it already sees the first event any handler receives.
///
/// ```rust,ignore
/// let bus = EventBus::builder()
///     .sync_middleware(AuditMiddleware)
///     .handler(ProcessPaymentHandler)
///     .handler(AuditLogHandler)
///     .dead_letter(LogDeadLetterHandler)
///     .deps(Deps::new().insert(db).insert(mailer))
///     .build()?;
/// ```
///
/// # Errors
///
/// [`build`](Self::build) returns [`EventBusError::InvalidConfig`] when
/// `max_concurrent_async` or `handler_timeout` was set to `0`
/// ([`ConfigError::ZeroConcurrency`], [`ConfigError::ZeroHandlerTimeout`]), or when the
/// [`default_subscription_policy`](Self::default_subscription_policy) sets retries
/// ([`ConfigError::RetryInDefaultPolicy`]), or when a type was inserted into
/// [`Deps`] twice ([`ConfigError::DuplicateDependency`]).
///
/// [`build`](Self::build) returns [`EventBusError::MissingDependency`] when a
/// registered handler requires a dependency that was not supplied via
/// [`deps`](Self::deps).
pub struct EventBusBuilder {
    config: BusConfig,
    handlers: Vec<Box<dyn HandlerDescriptor>>,
    dead_letter_handlers: Vec<Box<dyn DeadLetterDescriptor>>,
    middlewares: Vec<MiddlewareInstaller>,
    deps: Deps,
}

/// Installs one builder-registered middleware on the freshly built bus.
type MiddlewareInstaller = Box<dyn FnOnce(&EventBus) -> Result<(), EventBusError> + Send>;

impl std::fmt::Debug for EventBusBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventBusBuilder")
            .field("config", &self.config)
            .field("handlers", &self.handlers.len())
            .field("dead_letter_handlers", &self.dead_letter_handlers.len())
            .field("middlewares", &self.middlewares.len())
            .field("deps", &self.deps)
            .finish()
    }
}

impl EventBusBuilder {
    /// The [`shutdown_timeout`](Self::shutdown_timeout) used unless the builder sets another one.
    pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);

    pub(super) fn new() -> Self {
        Self {
            config: BusConfig {
                shutdown_timeout: Some(Self::DEFAULT_SHUTDOWN_TIMEOUT),
                ..BusConfig::default()
            },
            handlers: Vec::new(),
            dead_letter_handlers: Vec::new(),
            middlewares: Vec::new(),
            deps: Deps::new(),
        }
    }

    /// Set a per-invocation timeout for async handler tasks.
    ///
    /// If an async handler does not complete within this duration it is
    /// cancelled and treated as a failure (subject to the listener's
    /// subscription policy). Sync handlers are not affected.
    ///
    /// **Default:** no timeout (handlers may run indefinitely).
    ///
    /// # Errors
    ///
    /// [`build`](Self::build) will return an error if `timeout` is zero.
    pub fn handler_timeout(mut self, timeout: Duration) -> Self {
        self.config.handler_timeout = Some(timeout);
        self
    }

    /// Set the maximum number of async handler tasks that may run concurrently.
    ///
    /// When this limit is reached, [`EventBus::publish`](crate::EventBus::publish)
    /// waits until a running async handler task finishes before spawning the
    /// next one (backpressure). A permit is held for the whole task, including
    /// retries. Sync handlers are not counted toward this limit.
    ///
    /// A `publish` awaited directly inside an async handler of the same bus does not wait: its
    /// tasks are spawned right away and wait for a permit themselves, so
    /// handlers publishing follow-up events do not deadlock the bus. Those waiting tasks are not
    /// bounded: a handler that publishes 10 000 events queues 10 000 tasks (and their events) in
    /// memory, and whatever is still queued when the shutdown deadline passes is aborted without a
    /// dead letter. Bound bursts yourself (e.g. batch the work into one event). A publish into
    /// another bus with a limit does wait, so two buses whose async handlers
    /// publish into each other can deadlock at their limits. This also does
    /// not extend to tasks the handler spawns itself: a handler that awaits a
    /// `tokio::spawn`ed task which publishes can deadlock when every permit is
    /// held (`spawn_blocking` + `Handle::block_on` too). Publish directly from the handler instead.
    /// A publish that waits more than 5 s for a permit logs a `publish.permit_wait` warning, and a
    /// [`handler_timeout`](Self::handler_timeout) frees a stuck handler's permit.
    ///
    /// If a shutdown deadline passes while publishers wait for a permit, those
    /// `publish` calls return [`EventBusError::Stopped`](crate::EventBusError::Stopped).
    ///
    /// **Default:** unlimited (`None`).
    ///
    /// # Errors
    ///
    /// [`build`](Self::build) will return an error if `max` is `0`.
    pub fn max_concurrent_async(mut self, max: usize) -> Self {
        self.config.max_concurrent_async = Some(max);
        self
    }

    /// Set the fallback subscription policy applied to new subscriptions (async
    /// and sync) that do not specify an explicit policy: `order`, `dead_letter`, `timeout` and
    /// `max_concurrent` (each listener gets its own limit).
    ///
    /// Retries are per listener only: a policy that sets `max_retries`, `retry_strategy`
    /// or `retry_if` makes [`build`](Self::build) fail with
    /// [`ConfigError::RetryInDefaultPolicy`](crate::ConfigError::RetryInDefaultPolicy).
    ///
    /// Overridden on a per-subscription basis by
    /// [`EventBus::subscribe_with_policy`].
    ///
    /// Explicit policies start from [`SubscriptionPolicy::default()`], not from this
    /// one: build them from [`EventBus::default_policy`] to keep these settings.
    /// The policy's `name` is ignored here.
    ///
    /// **Default:** [`SubscriptionPolicy::default()`].
    pub fn default_subscription_policy(mut self, policy: SubscriptionPolicy) -> Self {
        self.config.default_policy = policy;
        self
    }

    /// Set a deadline for draining in-flight async tasks during shutdown.
    ///
    /// If tasks do not complete within this duration after [`EventBus::shutdown`]
    /// is called they are aborted and shutdown returns
    /// [`EventBusError::ShutdownTimeout`]. `Duration::ZERO` aborts them right away.
    ///
    /// **Default:** [`DEFAULT_SHUTDOWN_TIMEOUT`](Self::DEFAULT_SHUTDOWN_TIMEOUT) (30 s), so a
    /// wedged or endlessly re-publishing bus cannot hang process exit. Use
    /// [`shutdown_timeout_unbounded`](Self::shutdown_timeout_unbounded) to wait indefinitely.
    pub fn shutdown_timeout(mut self, timeout: Duration) -> Self {
        self.config.shutdown_timeout = Some(timeout);
        self
    }

    /// Make [`EventBus::shutdown`] wait for in-flight work without a deadline.
    ///
    /// A listener that keeps re-publishing, or a bus wedged at the
    /// [`max_concurrent_async`](Self::max_concurrent_async) limit, then makes
    /// `shutdown` hang forever. Prefer a generous [`shutdown_timeout`](Self::shutdown_timeout).
    pub fn shutdown_timeout_unbounded(mut self) -> Self {
        self.config.shutdown_timeout = None;
        self
    }

    /// Register a handler to be subscribed during [`build`](Self::build).
    ///
    /// The handler's [`HandlerDescriptor::register`] method is called once with
    /// the newly-created bus and the [`Deps`] container provided via
    /// [`deps`](Self::deps). Any required dependencies must be present in `Deps`
    /// by the time `build` is called or it will return
    /// [`EventBusError::MissingDependency`].
    ///
    /// **Lifetime:** [`build`](Self::build) discards the returned
    /// [`Subscription`](crate::Subscription), so the handler stays subscribed; to
    /// remove it later, unsubscribe by its id from [`EventBus::stats`](crate::EventBus::stats).
    ///
    /// **Note:** This method accepts `impl HandlerDescriptor`. Passing a
    /// dead-letter handler (which only implements [`DeadLetterDescriptor`]) is a
    /// compile-time error — use [`dead_letter`](Self::dead_letter) instead.
    pub fn handler(mut self, handler: impl HandlerDescriptor) -> Self {
        self.handlers.push(Box::new(handler));
        self
    }

    /// Register a dead-letter handler to be subscribed during [`build`](Self::build).
    ///
    /// The handler's [`DeadLetterDescriptor::register_dead_letter`] method is
    /// called once. Dead-letter handlers must implement
    /// [`SyncEventHandler<DeadLetter>`](crate::SyncEventHandler) — passing an
    /// async handler is a compile-time error.
    ///
    /// **Lifetime:** [`build`](Self::build) discards the returned
    /// [`Subscription`](crate::Subscription), so the handler stays subscribed; to
    /// remove it later, unsubscribe by its id from [`EventBus::stats`](crate::EventBus::stats).
    ///
    /// **Note:** Passing a regular handler that only implements
    /// [`HandlerDescriptor`] (not [`DeadLetterDescriptor`]) is a compile-time
    /// error — use [`handler`](Self::handler) instead.
    pub fn dead_letter(mut self, handler: impl DeadLetterDescriptor) -> Self {
        self.dead_letter_handlers.push(Box::new(handler));
        self
    }

    /// Add a global async middleware, installed by [`build`](Self::build) before any handler
    /// is registered (see [`EventBus::add_middleware`]). Builder middleware runs in the order
    /// it was added, before middleware added to the bus later.
    pub fn middleware(mut self, middleware: impl Middleware) -> Self {
        self.middlewares.push(Box::new(move |bus| bus.add_middleware(middleware).map(drop)));
        self
    }

    /// Add a global sync middleware (a type or a closure), installed by [`build`](Self::build)
    /// before any handler is registered (see [`EventBus::add_sync_middleware`]).
    pub fn sync_middleware(mut self, middleware: impl SyncMiddleware) -> Self {
        self.middlewares.push(Box::new(move |bus| bus.add_sync_middleware(middleware).map(drop)));
        self
    }

    /// Add an async middleware for event type `E`, installed by [`build`](Self::build)
    /// before any handler is registered (see [`EventBus::add_typed_middleware`]).
    pub fn typed_middleware<E, M>(mut self, middleware: M) -> Self
    where
        E: Event,
        M: TypedMiddleware<E>,
    {
        self.middlewares
            .push(Box::new(move |bus| bus.add_typed_middleware::<E, M>(middleware).map(drop)));
        self
    }

    /// Add a sync middleware (a type or a closure) for event type `E`, installed by
    /// [`build`](Self::build) before any handler is registered
    /// (see [`EventBus::add_typed_sync_middleware`]).
    pub fn typed_sync_middleware<E, M>(mut self, middleware: M) -> Self
    where
        E: Event,
        M: TypedSyncMiddleware<E>,
    {
        self.middlewares
            .push(Box::new(move |bus| bus.add_typed_sync_middleware::<E, M>(middleware).map(drop)));
        self
    }

    /// Supply the dependency container used to inject dependencies into
    /// registered handlers.
    ///
    /// Call [`Deps::new()`] and chain [`insert`](Deps::insert) calls to build
    /// the container:
    ///
    /// ```rust,ignore
    /// .deps(Deps::new().insert(db_pool).insert(mailer))
    /// ```
    ///
    /// Calling it again merges the containers; a type supplied twice makes
    /// [`build`](Self::build) fail with
    /// [`ConfigError::DuplicateDependency`](crate::ConfigError::DuplicateDependency).
    ///
    /// **Default:** an empty [`Deps`] container (suitable when no handlers
    /// require dependencies).
    pub fn deps(mut self, deps: Deps) -> Self {
        self.deps.merge(deps);
        self
    }

    /// Consume the builder, construct the [`EventBus`], and register all
    /// handlers.
    ///
    /// This method:
    /// 1. Validates configuration (returns [`EventBusError::InvalidConfig`] on
    ///    invalid settings).
    /// 2. Creates the [`EventBus`] runtime.
    /// 3. Installs the middleware added via [`middleware`](Self::middleware) and its
    ///    siblings, in registration order.
    /// 4. Calls [`HandlerDescriptor::register`] for each handler added via
    ///    [`handler`](Self::handler), in registration order.
    /// 5. Calls [`DeadLetterDescriptor::register_dead_letter`] for each handler
    ///    added via [`dead_letter`](Self::dead_letter), in registration order.
    ///
    /// # Errors
    ///
    /// - [`EventBusError::InvalidConfig`] — `max_concurrent_async` (or the default policy's `max_concurrent`) is `0`
    ///   ([`ConfigError::ZeroConcurrency`]) or `handler_timeout` (or the default
    ///   policy's `timeout`) is zero ([`ConfigError::ZeroHandlerTimeout`]), or the default
    ///   policy sets retries ([`ConfigError::RetryInDefaultPolicy`]), or a type was
    ///   inserted into [`Deps`] twice ([`ConfigError::DuplicateDependency`]).
    /// - [`EventBusError::MissingDependency`] — a registered handler requires a
    ///   dependency that was not supplied via [`deps`](Self::deps).
    /// - [`EventBusError::Stopped`] — should not occur during build, but
    ///   propagated from subscription calls for completeness.
    pub fn build(self) -> Result<EventBus, EventBusError> {
        if self.config.max_concurrent_async == Some(0) || self.config.default_policy.max_concurrent == Some(0) {
            return Err(ConfigError::ZeroConcurrency.into());
        }
        if self.config.handler_timeout == Some(Duration::ZERO) || self.config.default_policy.timeout == Some(Duration::ZERO) {
            return Err(ConfigError::ZeroHandlerTimeout.into());
        }
        let default = &self.config.default_policy;
        if default.max_retries > 0 || default.retry_strategy.is_some() || default.retry_if.is_some() {
            return Err(ConfigError::RetryInDefaultPolicy.into());
        }
        if let Some(type_name) = self.deps.duplicate() {
            return Err(ConfigError::DuplicateDependency { type_name }.into());
        }

        let bus = EventBus::from_config(self.config);

        // Middleware first, so no handler can see an event before it is filtered.
        for install in self.middlewares {
            install(&bus)?;
        }
        for descriptor in &self.handlers {
            let _ = descriptor.register(&bus, &self.deps)?;
        }
        for descriptor in &self.dead_letter_handlers {
            let _ = descriptor.register_dead_letter(&bus, &self.deps)?;
        }

        Ok(bus)
    }
}
