# jaeb-persistence

Database transaction adapters for [jaeb](https://crates.io/crates/jaeb)'s transactional events.
Don't depend on it directly: enable the matching jaeb feature instead.

```toml
[dependencies]
jaeb = { version = "0.8", features = ["sqlx"] }
```

That adds `TransactionalEvents::commit_with(tx)`: the database transaction is committed first, and the buffered
events are published only if that succeeded (Spring's `@TransactionalEventListener(AFTER_COMMIT)`).

| Feature | Transaction type |
|---|---|
| `sqlx` | `sqlx::Transaction<'_, DB>` (sqlx 0.9, any database) |

Other transaction types: implement `jaeb::DbTransaction` on a local newtype.
