use std::time::Duration;

use jaeb::{ConfigError, EventBus, EventBusError};

#[tokio::test]
async fn build_with_zero_handler_timeout_returns_error() {
    let result = EventBus::builder().handler_timeout(Duration::ZERO).build();
    match result {
        Err(EventBusError::InvalidConfig {
            error: ConfigError::ZeroHandlerTimeout,
            ..
        }) => {}
        Err(other) => panic!("expected InvalidConfig {{ error: ZeroHandlerTimeout }}, got {other}"),
        Ok(_) => panic!("expected error, got Ok"),
    }
}

#[tokio::test]
async fn build_with_nonzero_handler_timeout_succeeds() {
    let bus = EventBus::builder()
        .handler_timeout(Duration::from_millis(1))
        .build()
        .expect("non-zero handler_timeout should be valid");
    bus.shutdown().await.expect("shutdown");
}
