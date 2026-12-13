//! `TransactionalEvents::commit_with` against an in-memory SQLite database.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jaeb::CommitError;
use jaeb::{EventBus, sync_handler_fn};
use sqlx::{Connection, Executor, SqliteConnection};

struct OrderPlaced;

async fn setup() -> (SqliteConnection, EventBus, Arc<AtomicUsize>) {
    let mut conn = SqliteConnection::connect("sqlite::memory:").await.expect("connect sqlite");
    conn.execute(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE orders (id INTEGER PRIMARY KEY);
         CREATE TABLE lines (order_id INTEGER REFERENCES orders(id) DEFERRABLE INITIALLY DEFERRED);",
    )
    .await
    .expect("create schema");

    let bus = EventBus::builder().build().expect("build bus");
    let seen = Arc::new(AtomicUsize::new(0));
    let s = seen.clone();
    bus.subscribe(sync_handler_fn::<OrderPlaced, _>(move |_, _| {
        s.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }))
    .expect("subscribe");
    (conn, bus, seen)
}

#[tokio::test]
async fn db_commit_success_publishes() {
    let (mut conn, bus, seen) = setup().await;
    let mut tx = conn.begin().await.expect("begin");
    let mut events = bus.transactional();
    tx.execute("INSERT INTO orders (id) VALUES (1)").await.expect("insert");
    events.publish(OrderPlaced).expect("buffer");
    assert_eq!(seen.load(Ordering::SeqCst), 0);

    events.commit_with(tx).await.expect("commit");
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM orders").fetch_one(&mut conn).await.expect("count");
    assert_eq!(count, 1);
}

#[tokio::test]
async fn listener_failure_after_db_commit_keeps_data() {
    let (mut conn, bus, _seen) = setup().await;
    bus.subscribe(sync_handler_fn::<OrderPlaced, _>(|_, _| Err("listener down".into())))
        .expect("subscribe failing");
    let mut tx = conn.begin().await.expect("begin");
    let mut events = bus.transactional();
    tx.execute("INSERT INTO orders (id) VALUES (1)").await.expect("insert");
    events.publish(OrderPlaced).expect("buffer");

    let err = events.commit_with(tx).await.expect_err("listener fails");
    assert!(matches!(err, CommitError::Events(jaeb::EventBusError::HandlerFailed(_))), "got {err:?}");
    assert!(err.is_committed());
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM orders").fetch_one(&mut conn).await.expect("count");
    assert_eq!(count, 1, "the data is committed before the events are published");
}

#[tokio::test]
async fn db_commit_failure_discards_events() {
    let (mut conn, bus, seen) = setup().await;
    let mut tx = conn.begin().await.expect("begin");
    let mut events = bus.transactional();
    // Deferred FK violation: the INSERT succeeds, the COMMIT fails.
    tx.execute("INSERT INTO lines (order_id) VALUES (42)").await.expect("insert");
    events.publish(OrderPlaced).expect("buffer");

    let err = events.commit_with(tx).await.expect_err("commit must fail");
    assert!(matches!(err, CommitError::Database(_)), "got {err:?}");
    assert!(!err.is_committed());
    assert_eq!(seen.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn stopped_bus_rolls_back_instead_of_losing_events() {
    let (mut conn, bus, seen) = setup().await;
    let mut tx = conn.begin().await.expect("begin");
    let mut events = bus.transactional();
    tx.execute("INSERT INTO orders (id) VALUES (1)").await.expect("insert");
    events.publish(OrderPlaced).expect("buffer");
    bus.shutdown().await.expect("shutdown");

    let err = events.commit_with(tx).await.expect_err("bus stopped");
    assert!(matches!(err, CommitError::Stopped), "got {err:?}");
    assert!(!err.is_committed());
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM orders").fetch_one(&mut conn).await.expect("count");
    assert_eq!(count, 0, "the transaction must be rolled back");
}

#[tokio::test]
async fn stopped_bus_with_no_events_still_commits() {
    let (mut conn, bus, _seen) = setup().await;
    let mut tx = conn.begin().await.expect("begin");
    let events = bus.transactional();
    tx.execute("INSERT INTO orders (id) VALUES (1)").await.expect("insert");
    bus.shutdown().await.expect("shutdown");

    events.commit_with(tx).await.expect("nothing to publish, so the commit goes through");
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM orders").fetch_one(&mut conn).await.expect("count");
    assert_eq!(count, 1);
}

#[tokio::test]
async fn without_commit_nothing_is_published() {
    let (mut conn, bus, seen) = setup().await;
    {
        let mut tx = conn.begin().await.expect("begin");
        let mut events = bus.transactional();
        tx.execute("INSERT INTO orders (id) VALUES (1)").await.expect("insert");
        events.publish(OrderPlaced).expect("buffer");
        // tx and events dropped: rollback
    }
    bus.publish(()).await.expect("unrelated publish");
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM orders").fetch_one(&mut conn).await.expect("count");
    assert_eq!(count, 0);
}

/// The bus's own work during the shutdown drain may still publish, so its `commit_with` must commit, not roll back.
#[tokio::test]
async fn commit_with_inside_listener_during_drain_commits_and_publishes() {
    use std::sync::atomic::AtomicBool;
    use tokio::sync::Notify;

    struct FakeTx(Arc<AtomicBool>);
    impl jaeb::DbTransaction for FakeTx {
        type Error = std::convert::Infallible;
        async fn commit(self) -> Result<(), Self::Error> {
            self.0.store(true, Ordering::SeqCst);
            Ok(())
        }
    }
    #[derive(Clone)]
    struct Trigger;

    let (_conn, bus, seen) = setup().await;
    let committed = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    let result_tx = Arc::new(std::sync::Mutex::new(Some(result_tx)));
    bus.subscribe({
        let (committed, release) = (committed.clone(), release.clone());
        move |_: Trigger, bus: EventBus| {
            let (committed, release, result_tx) = (committed.clone(), release.clone(), result_tx.clone());
            async move {
                release.notified().await;
                let mut events = bus.transactional();
                events.publish(OrderPlaced)?;
                let result = events.commit_with(FakeTx(committed)).await.map_err(|e| e.to_string());
                let _ = result_tx.lock().expect("lock").take().expect("sender").send(result);
                Ok(())
            }
        }
    })
    .expect("subscribe async");
    bus.publish(Trigger).await.expect("publish trigger");

    let shutdown = tokio::spawn({
        let bus = bus.clone();
        async move { bus.shutdown().await }
    });
    while bus.is_running() {
        tokio::task::yield_now().await;
    }
    release.notify_one();
    shutdown.await.expect("join").expect("shutdown");

    result_rx.await.expect("listener result").expect("commit_with accepted during drain");
    assert!(committed.load(Ordering::SeqCst), "the transaction must be committed");
    assert_eq!(seen.load(Ordering::SeqCst), 1, "the follow-up event must be published");
}

#[test]
fn commit_with_future_is_send() {
    fn assert_send<T: Send>(_: T) {}
    #[allow(dead_code)]
    async fn check(events: jaeb::TransactionalEvents, tx: sqlx::Transaction<'static, sqlx::Sqlite>) {
        assert_send(events.commit_with(tx));
    }
}
