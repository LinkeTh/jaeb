# Design: transactional outbox adapter (not implemented)

Status: **proposal, deferred until after the 1.0 API review.** Nothing here exists yet.

## Problem

`TransactionalEvents::commit_with(tx)` commits the database transaction and then publishes the buffered events
(Spring's `@TransactionalEventListener(AFTER_COMMIT)`). That is not durable: if the process dies between the commit
and the publish, the events are lost although the data is saved. Spring has the same gap in core; Spring Modulith's
Event Publication Registry closes it by writing one row per (event, transactional listener) inside the business
transaction, marking it completed when the listener succeeds, and resubmitting incomplete rows (on restart via
`spring.modulith.events.republish-outstanding-events-on-restart`, or through the `IncompleteEventPublications` /
`FailedEventPublications` APIs).

## Scope rule

jaeb provides **interfaces and the flow only**, like `jaeb-persistence` does for transactions today:

- no tables, schemas, migrations, SQL or queries in jaeb;
- no serialization format chosen by jaeb (no serde requirement);
- the user, or a later per-database adapter behind a feature in `jaeb-persistence`, implements the storage.

## Pieces

### 1. `OutboxStore` (in `jaeb-persistence`, DB side; no dependency on jaeb)

```rust
pub struct OutboxRecord {
    pub id: OutboxId,              // assigned by the store or generated (u128 / UUID bytes); opaque to jaeb
    pub event_type: &'static str,  // stable key from the registry, NOT std::any::type_name
    pub payload: Vec<u8>,
    pub created_at: std::time::SystemTime,
}

pub trait OutboxStore<Tx: DbTransaction>: Send + Sync {
    type Error;
    /// Insert the records inside the caller's open transaction.
    fn append(&self, tx: &mut Tx, records: &[OutboxRecord]) -> impl Future<Output = Result<(), Self::Error>> + Send;
    /// Up to `limit` pending records, oldest first. Multi-instance deployments lock rows here
    /// (e.g. `FOR UPDATE SKIP LOCKED`); that is the store's concern.
    fn fetch_pending(&self, limit: usize) -> impl Future<Output = Result<Vec<StoredRecord>, Self::Error>> + Send;
    fn mark_published(&self, id: &OutboxId) -> impl Future<Output = Result<(), Self::Error>> + Send;
    fn mark_failed(&self, id: &OutboxId, attempts: u32, error: &str) -> impl Future<Output = Result<(), Self::Error>> + Send;
}
```

`StoredRecord` = `OutboxRecord` with an owned `event_type: String` and `attempts: u32`. Cleanup of published rows
(delete / archive / keep, like Modulith's completion modes) stays with the user.

### 2. `OutboxRegistry` (in jaeb, feature `outbox`)

Declares which event types are durable and how to encode them. Only registered types go to the outbox; all other
buffered events keep today's non-durable behaviour.

```rust
let registry = OutboxRegistry::new()
    .register::<OrderPlaced>("order.placed", encode, decode); // fn(&E) -> Result<Vec<u8>, BoxError>, fn(&[u8]) -> Result<E, BoxError>
```

The key is a stable string chosen by the user (renaming a Rust type must not orphan stored rows). Optional
`serde_json` helpers behind a separate feature (`register_json::<E>("order.placed")`) are a convenience, not the API.

### 3. `TransactionalEvents::commit_with_outbox(tx, &store, &registry)`

1. Encode every buffered event whose type is registered; an encode error aborts before anything is written
   (`CommitError::Encode`), the transaction is dropped (rolled back).
2. `store.append(&mut tx, records)` inside the transaction (`CommitError::Outbox`).
3. Stopped-bus check as in `commit_with` (rolls back, `CommitError::Stopped`).
4. `tx.commit()` (`CommitError::Database`).
   All variants above fail before the commit, so `CommitError::is_committed()` stays `false` for them; a variant for a
   failure after `tx.commit()` must be added to `is_committed()`.
5. Publish all buffered events in order, as `commit()` does.
6. For each durable record whose publish succeeded (`publish_and_wait`-style completion for async listeners, so
   "published" means "handled"), `store.mark_published(id)`; failures are left pending for the relay.

A crash after step 4 leaves the rows pending; the relay delivers them later. Steps 5–6 can be skipped per event when
the user wants relay-only delivery (option on the call, default off).

### 4. `OutboxRelay` (in jaeb, feature `outbox`)

```rust
OutboxRelay::new(bus.clone(), store, registry)
    .batch_size(100)
    .interval(Duration::from_secs(5))   // None = run once (e.g. at startup)
    .max_attempts(10)
    .run()                              // future; stops on bus.stopping()
    .await;
```

Loop: `fetch_pending` → decode by `event_type` (unknown key → `mark_failed`, WARN `outbox.unknown_type`) →
`publish_arc_and_wait` → `mark_published` on success, `mark_failed(attempts + 1)` on error. Metrics/logging follow the
existing conventions (`outbox.relay.published`, `outbox.relay.failed`, a pending gauge if the store can count cheaply).

## Delivery semantics (document loudly)

- **At-least-once.** A crash between publish and `mark_published` republishes: listeners must be idempotent.
- **Ordering** is per store fetch order only; no global ordering across instances.
- **Not exactly-once**, no deduplication in jaeb; a dedup key can live in the payload.
- Dead letters still apply to listener failures; the outbox row is marked by the publish outcome, not by dead letters.

## Open questions

- Per-listener rows (Modulith style: one row per transactional listener, so one failing listener does not redeliver to
  the others) vs per-event rows (simpler; redelivers to all listeners). Proposal: per-event first, listener-level later
  if needed, because jaeb listeners are registered at runtime and have no stable identity across restarts unless named.
- `OutboxId` type: opaque bytes vs generic associated type on the store.
- Whether `commit_with` and `commit_with_outbox` should merge into one method taking an optional outbox.

## Out of scope

Tables/SQL/migrations, a built-in serializer, broker externalization (Kafka/RabbitMQ), exactly-once delivery,
cross-process subscribers.
