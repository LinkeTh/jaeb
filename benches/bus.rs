//! Criterion benchmarks for the publish hot paths. Run with `cargo bench`.

use std::time::Instant;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use jaeb::{AnyEvent, EventBus, EventHandler, HandlerResult, MiddlewareDecision, SyncEventHandler, middleware_fn};
use tokio::runtime::Runtime;

struct Ping;

struct NoopSync;

impl SyncEventHandler<Ping> for NoopSync {
    fn handle(&self, _event: &Ping, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
}

struct NoopAsync;

impl EventHandler<Ping> for NoopAsync {
    async fn handle(&self, _event: &Ping, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
}

const LISTENERS: [usize; 3] = [1, 10, 100];
const PUBLISHERS: u64 = 8;

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime")
}

fn bus() -> EventBus {
    EventBus::builder().build().expect("build bus")
}

fn publish_sync(c: &mut Criterion) {
    let rt = runtime();
    let mut group = c.benchmark_group("publish_sync");
    for n in LISTENERS {
        let bus = bus();
        for _ in 0..n {
            bus.subscribe(NoopSync).expect("subscribe");
        }
        group.bench_with_input(BenchmarkId::from_parameter(n), &bus, |b, bus| {
            b.to_async(&rt).iter(|| async { bus.publish(Ping).await.expect("publish") });
        });
    }
    group.finish();
}

fn publish_async(c: &mut Criterion) {
    let rt = runtime();
    let mut group = c.benchmark_group("publish_async");
    for n in LISTENERS {
        let bus = bus();
        for _ in 0..n {
            bus.subscribe(NoopAsync).expect("subscribe");
        }
        group.bench_with_input(BenchmarkId::from_parameter(n), &bus, |b, bus| {
            // wait_idle: publish returns once the tasks are spawned; waiting until they finish counts their real cost.
            b.to_async(&rt).iter(|| async {
                bus.publish(Ping).await.expect("publish");
                bus.wait_idle().await;
            });
        });
    }
    group.finish();
}

fn publish_contended(c: &mut Criterion) {
    let rt = runtime();
    let bus = bus();
    bus.subscribe(NoopSync).expect("subscribe");
    let mut group = c.benchmark_group("publish_contended");
    // One iteration = one publish from each of the PUBLISHERS concurrent tasks.
    group.throughput(Throughput::Elements(PUBLISHERS));
    group.bench_function(BenchmarkId::from_parameter(format!("{PUBLISHERS}_publishers")), |b| {
        b.to_async(&rt).iter_custom(|iters| {
            let bus = bus.clone();
            async move {
                let mut tasks = tokio::task::JoinSet::new();
                let start = Instant::now();
                for _ in 0..PUBLISHERS {
                    let bus = bus.clone();
                    tasks.spawn(async move {
                        for _ in 0..iters {
                            bus.publish(Ping).await.expect("publish");
                        }
                    });
                }
                tasks.join_all().await;
                start.elapsed()
            }
        });
    });
    group.finish();
}

fn subscribe_churn(c: &mut Criterion) {
    let rt = runtime();
    let mut group = c.benchmark_group("subscribe_churn");
    for n in LISTENERS {
        let bus = bus();
        for _ in 0..n {
            bus.subscribe(NoopSync).expect("subscribe");
        }
        // Each iteration swaps the snapshot twice (subscribe, guard drop) around one publish.
        group.bench_with_input(BenchmarkId::from_parameter(n), &bus, |b, bus| {
            b.to_async(&rt).iter(|| async {
                let guard = bus.subscribe(NoopSync).expect("subscribe").into_guard();
                bus.publish(Ping).await.expect("publish");
                drop(guard);
            });
        });
    }
    group.finish();
}

fn publish_no_listener(c: &mut Criterion) {
    let rt = runtime();
    let bus = bus();
    c.bench_function("publish_no_listener", |b| {
        b.to_async(&rt).iter(|| async { bus.publish(Ping).await.expect("publish") });
    });
}

fn publish_sync_global_middleware(c: &mut Criterion) {
    let rt = runtime();
    let bus = bus();
    bus.subscribe(NoopSync).expect("subscribe");
    bus.add_middleware(middleware_fn::<AnyEvent, _>(|_| MiddlewareDecision::Continue))
        .expect("add middleware");
    c.bench_function("publish_sync_global_middleware", |b| {
        b.to_async(&rt).iter(|| async { bus.publish(Ping).await.expect("publish") });
    });
}

fn publish_sync_plus_wildcard(c: &mut Criterion) {
    let rt = runtime();
    let bus = bus();
    bus.subscribe(NoopSync).expect("subscribe");
    bus.subscribe_all(|_: &AnyEvent, _: &EventBus| -> HandlerResult { Ok(()) })
        .expect("subscribe_all");
    c.bench_function("publish_sync_plus_wildcard", |b| {
        b.to_async(&rt).iter(|| async { bus.publish(Ping).await.expect("publish") });
    });
}

criterion_group!(
    benches,
    publish_sync,
    publish_async,
    publish_contended,
    subscribe_churn,
    publish_no_listener,
    publish_sync_global_middleware,
    publish_sync_plus_wildcard
);
criterion_main!(benches);
