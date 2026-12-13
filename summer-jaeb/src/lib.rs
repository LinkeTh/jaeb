// docs.rs: label every feature-gated item with the feature it needs.
#![cfg_attr(docsrs, feature(doc_cfg))]

mod config;

use std::time::Duration;

use jaeb::EventBus;
use summer::app::AppBuilder;
use summer::async_trait;
use summer::config::ConfigRegistry;
use summer::plugin::{MutableComponentRegistry, Plugin};
use tracing::{error, info};

use crate::config::Config;

pub use crate::config::Config as JaebConfig;

// Re-export the proc macro so users write `use summer_jaeb::event_listener;`
pub use summer_jaeb_macros::event_listener;

#[cfg(feature = "sqlx")]
pub use jaeb::{CommitError, DbTransaction};

// ── Auto-registration infrastructure ─────────────────────────────────────────

/// Iterate all auto-registered listener registrars discovered via `inventory`.
///
/// This is an internal helper used by `SummerJaeb::build()`. The double reference
/// (`&'static dyn`) comes from how `inventory` stores and iterates trait objects.
pub(crate) fn auto_listeners() -> impl Iterator<Item = &'static &'static dyn _private::TypedListenerRegistrar> {
    inventory::iter::<&'static dyn _private::TypedListenerRegistrar>.into_iter()
}

/// Items used by macro-generated code.
///
/// This module is **not** part of the public API — it exists solely so that
/// `#[event_listener]` expansion can reference `inventory` and the registrar trait without requiring
/// downstream crates to add `inventory` as a direct dependency.
#[doc(hidden)]
pub mod _private {
    pub use inventory;

    use jaeb::EventBus;
    use summer::app::AppBuilder;

    /// Trait implemented by macro-generated registrar structs.
    ///
    /// Each `#[event_listener]` invocation generates a type that implements this trait.
    /// The `SummerJaeb` plugin collects all implementations via `inventory` and calls
    /// `register()` during startup.
    ///
    /// Uses `AppBuilder` directly because summer's `ComponentRegistry` trait is not
    /// dyn-compatible (it has generic methods like `get_component<T>()`).
    pub trait TypedListenerRegistrar: Send + Sync + 'static {
        /// Subscribe this listener to the event bus, resolving any required state
        /// from the application's component registry.
        fn register(&self, bus: &EventBus, app: &AppBuilder);
    }

    // Collect `&'static dyn TypedListenerRegistrar` — matches summer-rs's own pattern
    // for `inventory::collect!(&'static dyn Plugin)`.
    inventory::collect!(&'static dyn TypedListenerRegistrar);
}

// ── Plugin ───────────────────────────────────────────────────────────────────

/// summer-rs plugin that registers a [`jaeb::EventBus`] as an application component
/// and auto-subscribes all `#[event_listener]` functions.
///
/// Listeners are registered in `inventory` (link) order, so listeners with equal `order`
/// have no defined relative order (as in Spring); give distinct values when order matters.
///
/// # Plugin Dependencies
///
/// If your `#[event_listener]` functions inject components (via `Component<T>`),
/// those components must be registered by plugins that are built **before**
/// `SummerJaeb`. Declare the providing plugins as dependencies so the summer-rs
/// runtime can enforce the correct build order:
///
/// ```rust,ignore
/// use summer::App;
/// use summer_jaeb::SummerJaeb;
///
/// App::new()
///     .add_plugin(DbPoolPlugin)
///     .add_plugin(SummerJaeb::new().with_dependency("DbPoolPlugin"))
///     .run()
///     .await;
/// ```
///
/// The runtime guarantees that `DbPoolPlugin` is built before `SummerJaeb`,
/// regardless of the order they are added.
///
/// # Shutdown
///
/// The plugin registers a summer shutdown hook that calls [`EventBus::shutdown()`],
/// draining in-flight handlers (bounded by `shutdown_timeout_ms`, 30 s by default).
/// A shutdown timeout is logged as an error and does not abort other shutdown hooks.
/// Calling `shutdown()` manually beforehand is harmless (it is idempotent).
///
/// # Panics
///
/// The plugin panics during [`build`](Plugin::build) if:
/// - The `[jaeb]` config section cannot be deserialized (wrong types or unknown keys).
/// - The resulting `EventBusBuilder` configuration is invalid (e.g. `max_concurrent_async = 0`).
///
/// # Usage
///
/// ```toml
/// # Cargo.toml
/// [dependencies]
/// jaeb = "0.8"
/// summer = "0.7"
/// summer-jaeb = "0.8"
/// # Optional: enable handler timing metrics
/// # summer-jaeb = { version = "0.8", features = ["metrics"] }
/// ```
///
/// ```rust,ignore
/// use summer::App;
/// use summer_jaeb::SummerJaeb;
///
/// #[tokio::main]
/// async fn main() {
///     App::new()
///         .add_plugin(SummerJaeb::new())
///         .run()
///         .await;
/// }
/// ```
///
/// Configuration (`app.toml`):
/// ```toml
/// [jaeb]
/// handler_timeout_ms = 5000
/// max_concurrent_async = 100
/// shutdown_timeout_ms = 10000
/// publish_permit_timeout_ms = 500
/// ```
///
/// If the `[jaeb]` section is missing, builder defaults are used. An invalid
/// section (wrong types or unknown keys) is a fatal startup error.
///
/// Retrieve the bus elsewhere via dependency injection:
/// ```rust,ignore
/// use jaeb::EventBus;
/// use summer::plugin::ComponentRegistry;
///
/// let bus: EventBus = app.get_component().unwrap();
/// ```
pub struct SummerJaeb {
    deps: Vec<String>,
}

impl SummerJaeb {
    /// Create a new `SummerJaeb` plugin with no declared dependencies.
    pub fn new() -> Self {
        Self { deps: Vec::new() }
    }

    /// Declare that this plugin depends on another named plugin.
    ///
    /// The summer-rs runtime will build the named plugin before building
    /// `SummerJaeb`. Can be chained: `.with_dependency("A").with_dependency("B")`.
    pub fn with_dependency(mut self, name: impl Into<String>) -> Self {
        self.deps.push(name.into());
        self
    }

    /// Declare multiple plugin dependencies at once.
    ///
    /// ```rust,ignore
    /// SummerJaeb::new().with_dependencies(["DbPoolPlugin", "CachePlugin"])
    /// ```
    pub fn with_dependencies(mut self, names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.deps.extend(names.into_iter().map(Into::into));
        self
    }
}

impl Default for SummerJaeb {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Plugin for SummerJaeb {
    async fn build(&self, app: &mut AppBuilder) {
        // A missing [jaeb] section deserializes to defaults, so an error here is a real misconfiguration.
        let config = app.get_config::<Config>().unwrap_or_else(|err| {
            error!(error = %err, "summer-jaeb: invalid [jaeb] configuration");
            panic!("summer-jaeb: {err}");
        });

        let mut builder = EventBus::builder();

        if let Some(ms) = config.handler_timeout_ms {
            builder = builder.handler_timeout(Duration::from_millis(ms));
        }
        if let Some(max) = config.max_concurrent_async {
            builder = builder.max_concurrent_async(max);
        }
        if let Some(ms) = config.shutdown_timeout_ms {
            builder = builder.shutdown_timeout(Duration::from_millis(ms));
        }
        if let Some(ms) = config.publish_permit_timeout_ms {
            builder = builder.publish_permit_timeout(Duration::from_millis(ms));
        }

        let bus = match builder.build() {
            Ok(bus) => bus,
            Err(err) => {
                // A bad configuration is a fatal
                // startup error — there is no sensible fallback.
                error!(error = %err, "summer-jaeb: invalid event bus configuration");
                panic!("summer-jaeb: {err}");
            }
        };
        app.add_component(bus.clone());

        let shutdown_bus = bus.clone();
        app.add_shutdown_hook(move |_| {
            Box::new(async move {
                // Log instead of returning Err: summer skips the remaining shutdown hooks on Err.
                if let Err(err) = shutdown_bus.shutdown().await {
                    error!(error = %err, "summer-jaeb: event bus shutdown failed");
                }
                Ok("jaeb event bus shut down".to_string())
            })
        });

        // Auto-register all #[event_listener] functions discovered by inventory
        let listeners: Vec<_> = auto_listeners().collect();
        info!(count = listeners.len(), "summer-jaeb: auto-registering event listeners");
        for registrar in listeners {
            registrar.register(&bus, app);
        }
    }

    fn name(&self) -> &str {
        "SummerJaeb"
    }

    fn dependencies(&self) -> Vec<&str> {
        self.deps.iter().map(String::as_str).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use summer::plugin::Plugin;

    #[test]
    fn default_has_no_dependencies() {
        let plugin = SummerJaeb::default();
        assert!(plugin.dependencies().is_empty());
    }

    #[test]
    fn new_has_no_dependencies() {
        let plugin = SummerJaeb::new();
        assert!(plugin.dependencies().is_empty());
    }

    #[test]
    fn with_dependency_adds_single_dep() {
        let plugin = SummerJaeb::new().with_dependency("DbPoolPlugin");
        assert_eq!(plugin.dependencies(), vec!["DbPoolPlugin"]);
    }

    #[test]
    fn with_dependencies_adds_multiple_deps() {
        let plugin = SummerJaeb::new().with_dependencies(["A", "B", "C"]);
        assert_eq!(plugin.dependencies(), vec!["A", "B", "C"]);
    }

    #[test]
    fn chained_with_dependency() {
        let plugin = SummerJaeb::new().with_dependency("First").with_dependency("Second");
        assert_eq!(plugin.dependencies(), vec!["First", "Second"]);
    }
}
