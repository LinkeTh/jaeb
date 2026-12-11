//! `publish_and_wait` with a listener task that panics outside the handler's own `catch_unwind`.
//! Its own test binary: it installs a tracing subscriber, and tracing caches callsite interest per process.

#[derive(Debug)]
struct BadDisplay;

impl std::fmt::Display for BadDisplay {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        panic!("Display exploded")
    }
}

impl std::error::Error for BadDisplay {}

/// A panic outside the handler's own `catch_unwind` (here: formatting the error for the failure log) is a failure,
/// not a shutdown-timeout abort.
#[tokio::test(flavor = "current_thread")]
async fn task_panic_outside_handler_is_reported_as_failure() {
    // A subscriber, so the failure log actually formats the error (and panics in `Display`).
    let _guard = tracing::subscriber::set_default(tracing_subscriber::fmt().with_test_writer().finish());
    let bus = jaeb::EventBus::builder().build().expect("build bus");
    bus.subscribe(|_: PanicPing, _: jaeb::EventBus| async { Err(Box::new(BadDisplay) as jaeb::HandlerError) })
        .expect("subscribe");
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), bus.publish_and_wait(PanicPing))
        .await
        .expect("no hang");
    match result {
        Err(jaeb::EventBusError::AsyncHandlersFailed { failures, .. }) => {
            assert_eq!(failures.len(), 1);
            assert!(failures[0].error.downcast_ref::<jaeb::HandlerPanicked>().is_some());
        }
        other => panic!("expected AsyncHandlersFailed, got {other:?}"),
    }
}

#[derive(Clone)]
struct PanicPing;
