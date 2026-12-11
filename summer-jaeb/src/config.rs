use schemars::JsonSchema;
use serde::Deserialize;
use summer::config::Configurable;

/// Configuration for the summer-jaeb plugin.
///
/// All fields are optional; unset fields fall back to the [`jaeb::EventBusBuilder`] defaults.
///
/// Example `app.toml`:
/// ```toml
/// [jaeb]
/// handler_timeout_ms = 5000
/// max_concurrent_async = 100
/// shutdown_timeout_ms = 10000
/// publish_permit_timeout_ms = 500
/// ```
#[derive(Debug, Default, Configurable, JsonSchema, Deserialize)]
#[config_prefix = "jaeb"]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct Config {
    /// Maximum time in milliseconds a single async handler invocation may run before
    /// being treated as a failure ([`jaeb::EventBusBuilder::handler_timeout`]). Defaults to no timeout;
    /// `0` is rejected at startup.
    pub handler_timeout_ms: Option<u64>,

    /// Maximum number of async handler tasks that may execute concurrently.
    /// Defaults to unlimited.
    pub max_concurrent_async: Option<usize>,

    /// Maximum time in milliseconds [`jaeb::EventBus::shutdown`] will wait for in-flight
    /// async tasks to complete. Defaults to jaeb's 30 s
    /// ([`jaeb::EventBusBuilder::DEFAULT_SHUTDOWN_TIMEOUT`]); `0` aborts in-flight tasks right away.
    /// There is no unbounded setting here: use a large value to wait longer.
    pub shutdown_timeout_ms: Option<u64>,

    /// Maximum time in milliseconds `publish` waits for a `max_concurrent_async` permit before failing with
    /// [`jaeb::EventBusError::PermitTimeout`] ([`jaeb::EventBusBuilder::publish_permit_timeout`]).
    /// Defaults to waiting as long as it takes.
    pub publish_permit_timeout_ms: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_default_all_none() {
        let cfg = Config::default();
        assert!(cfg.handler_timeout_ms.is_none());
        assert!(cfg.max_concurrent_async.is_none());
        assert!(cfg.shutdown_timeout_ms.is_none());
    }

    #[test]
    fn config_full_deserialize() {
        let json = r#"{
            "handler_timeout_ms": 5000,
            "max_concurrent_async": 100,
            "shutdown_timeout_ms": 10000,
            "publish_permit_timeout_ms": 250
        }"#;
        let cfg: Config = serde_json::from_str(json).expect("deserialize full config");
        assert_eq!(cfg.handler_timeout_ms, Some(5000));
        assert_eq!(cfg.max_concurrent_async, Some(100));
        assert_eq!(cfg.shutdown_timeout_ms, Some(10000));
        assert_eq!(cfg.publish_permit_timeout_ms, Some(250));
    }

    #[test]
    fn config_partial_deserialize() {
        let json = r#"{ "max_concurrent_async": 1024 }"#;
        let cfg: Config = serde_json::from_str(json).expect("deserialize partial config");
        assert_eq!(cfg.max_concurrent_async, Some(1024));
        assert!(cfg.handler_timeout_ms.is_none());
        assert!(cfg.shutdown_timeout_ms.is_none());
    }

    #[test]
    fn config_empty_object_deserialize() {
        let json = "{}";
        let cfg: Config = serde_json::from_str(json).expect("deserialize empty config");
        assert!(cfg.handler_timeout_ms.is_none());
        assert!(cfg.max_concurrent_async.is_none());
        assert!(cfg.shutdown_timeout_ms.is_none());
    }

    #[test]
    fn config_old_secs_keys_rejected() {
        for key in ["handler_timeout_secs", "shutdown_timeout_secs"] {
            let json = format!(r#"{{ "{key}": 5 }}"#);
            let err = serde_json::from_str::<Config>(&json).expect_err("the renamed `_secs` keys must be rejected");
            assert!(err.to_string().contains(key), "unexpected error: {err}");
        }
    }

    #[test]
    fn config_unknown_key_rejected() {
        let json = r#"{ "max_concurrent": 10 }"#;
        let err = serde_json::from_str::<Config>(json).expect_err("unknown key must be rejected");
        assert!(err.to_string().contains("max_concurrent"), "unexpected error: {err}");
    }
}
