use jaeb::{EventBus, EventBusError};

// ── Builder validation tests ─────────────────────────────────────────

#[tokio::test]
async fn build_with_zero_max_concurrent_async_returns_error() {
    let result = EventBus::builder().max_concurrent_async(0).build();
    match result {
        Err(EventBusError::InvalidConfig {
            error: jaeb::ConfigError::ZeroConcurrency,
            ..
        }) => {}
        Err(other) => panic!("expected InvalidConfig error, got {other}"),
        Ok(_) => panic!("expected error, got Ok"),
    }
}

#[tokio::test]
async fn build_with_valid_config_succeeds() {
    let bus = EventBus::builder().max_concurrent_async(4).build().expect("valid config should succeed");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn build_default_config_succeeds() {
    let bus = EventBus::builder().build().expect("default config should succeed");
    bus.shutdown().await.expect("shutdown");
}

#[test]
fn duplicate_dependency_type_fails_build() {
    struct Db(#[allow(dead_code)] &'static str);
    let err = EventBus::builder()
        .deps(jaeb::Deps::new().insert(Db("primary")).insert(Db("replica")))
        .build()
        .expect_err("a type inserted twice must fail build");
    assert!(err.to_string().contains("Db was inserted into Deps more than once"), "display: {err}");
    assert!(
        matches!(err, EventBusError::InvalidConfig { error: jaeb::ConfigError::DuplicateDependency { type_name: name, .. }, .. } if name.ends_with("Db")),
        "got {err:?}"
    );
}

#[test]
fn deps_called_twice_merges_and_rejects_overlap() {
    struct Db;
    struct Mailer;
    struct NeedsBoth;
    impl jaeb::HandlerDescriptor for NeedsBoth {
        fn register(&self, bus: &EventBus, deps: &jaeb::Deps) -> Result<jaeb::Subscription, EventBusError> {
            deps.get_required::<Db>()?;
            deps.get_required::<Mailer>()?;
            bus.subscribe(|_: &u8, _: &EventBus| -> jaeb::HandlerResult { Ok(()) })
        }
    }
    EventBus::builder()
        .handler(NeedsBoth)
        .deps(jaeb::Deps::new().insert(Db))
        .deps(jaeb::Deps::new().insert(Mailer))
        .build()
        .expect("both containers must be visible to handlers");

    let err = EventBus::builder()
        .deps(jaeb::Deps::new().insert(Db))
        .deps(jaeb::Deps::new().insert(Db))
        .build()
        .expect_err("a type supplied by two deps calls must fail build");
    assert!(
        matches!(err, EventBusError::InvalidConfig { error: jaeb::ConfigError::DuplicateDependency { type_name: name, .. }, .. } if name.ends_with("Db")),
        "got {err:?}"
    );
}

#[tokio::test]
async fn build_with_huge_max_concurrent_async_succeeds() {
    let bus = EventBus::builder()
        .max_concurrent_async(usize::MAX)
        .build()
        .expect("huge limit must not panic");
    bus.shutdown().await.expect("shutdown");
}

#[test]
fn same_value_type_and_its_arc_are_distinct_dependencies() {
    struct Db;
    let bus = EventBus::builder()
        .deps(jaeb::Deps::new().insert(Db).insert(std::sync::Arc::new(Db)))
        .build();
    assert!(bus.is_ok(), "T and Arc<T> are different types");
}
