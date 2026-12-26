# MVCC and Locking

This guide describes transaction visibility, isolation, lock waits, and
concurrency diagnostics. The default isolation level is `READ COMMITTED`.
For historical reads, see
[Time Travel Queries](mysql80-compatibility.md#time-travel-queries).

At RC and RR a plain SELECT uses a consistent snapshot and does not wait for another
transaction's row write lock. Older visible values are reconstructed from undo
when necessary. UPDATE, DELETE, and locking reads check the current row after
locking. Covering, full-text, spatial, vector, and ordinary index access all
respect the same transaction visibility rules. If a concurrent update moves an
index key, a covering `IN` lookup or index join still matches the key owned
by the visible row version. Reusing the old key on a different row does not
change the match in an existing snapshot.

## Commit Visibility

A successful COMMIT makes the transaction visible to the next RC statement.
Existing RC statement snapshots and RR transaction snapshots remain stable.
With strict durability, a successful COMMIT also completes the required WAL
synchronization. A durability or compensation failure can quarantine the
database until restart recovery; applications must handle an unsuccessful
commit explicitly. See [persistence and recovery](storage-format.md).

Set `WB_DURABILITY` at startup and check the `durability` metric in
`information_schema.WB_ENGINE_STATUS`. The read-only global variable
`innodb_flush_log_at_trx_commit` reports the active mode as 1 for `strict`,
2 for `relaxed` and 0 for `memory`. Attempting to set it returns error 1238.

## Snapshot Lifecycle and Isolation Levels

| Isolation level | Plain consistent read | Current read/write | Key boundaries |
| --- | --- | --- | --- |
| `READ UNCOMMITTED` | Each statement reads the latest heap version and sees other transactions' uncommitted INSERT/UPDATE/DELETE | Locks and reads the latest current version | Dirty reads allowed |
| `READ COMMITTED` (default) | Each statement takes a fresh committed snapshot | Re-reads the latest committed version after locking | Non-repeatable reads and phantoms allowed within one transaction |
| `REPEATABLE READ` | The first plain consistent read fixes the transaction snapshot, which is reused afterwards | Does not use the fixed old snapshot; reads the latest committed version after locking | Snapshot results are stable, but there are no gap/next-key/predicate locks; range inserts and write skew are not prevented |
| `SERIALIZABLE` | Multi-statement transactions take transaction-duration table S on the persistent user tables involved, then run the current statement view | DML takes table IX and row X | Table S blocks later DML on the same table; an autocommit single read-only statement needs no cross-statement locks |

For a materialized WITH query, the CTE definitions and the statement body
share the same statement snapshot. RC takes a fresh snapshot even when the
previous statement used the same CTE. A pinned RR snapshot still lasts until
transaction end.

### Consistent and Current Reads

- An ordinary RC or RR `SELECT` takes no row locks. It can follow undo past an uncommitted version. A `SERIALIZABLE` read can wait for a conflicting table lock.
- `SELECT ... FOR UPDATE`, `FOR SHARE`, `UPDATE`, and `DELETE` are current reads. Candidate rows may first be found via snapshot/index, but after acquiring locks the current heap version must be re-read and WHERE re-evaluated, avoiding lost updates or modification of rows that no longer match after changes during the wait.
- Batch updates and deletes can reuse the physical layout observed during a locked current read of a direct heap row. This avoids a second lookup for inline values and reserved undo slots. Forwarded rows and uncertain layouts use the regular storage checks. Each modified row keeps its own undo history.
- With transaction WAL buffering enabled, a batch of locked rows on the same heap page can share a page latch for fixed-size updates or inline tombstones. Sparse updates recheck the original bytes after preparing undo. If a previous rollback left compact row headers, the engine can repack the page once to accommodate their undo pointers. Slot IDs stay fixed. Changes to the encoded value length, migration and changes to external chains use the ordinary write paths. Each change retains its own redo and undo identity. The page stays pinned until the buffered redo has been published. This does not change row visibility or savepoint boundaries.
- For a single-table `DELETE` on an unpartitioned table, another transaction can replace a candidate with a new physical row under the same non-NULL unique key. The delete rechecks the replacement against the full predicate. This also applies when the search uses only a prefix of a composite unique key. Only successful deletions count toward `LIMIT`. A search that finds no candidate does not reserve a missing key for a later `INSERT`.

`START TRANSACTION` by itself does not fix the RR snapshot; the first consistent read does. `START TRANSACTION WITH CONSISTENT SNAPSHOT` is effective only under RR; other isolation levels produce a warning. Both READ ONLY and READ WRITE RR transactions establish the snapshot on the first consistent read; WITH CONSISTENT SNAPSHOT pins it at transaction start. `READ ONLY` is only an access mode: RC read-only transactions still refresh the snapshot per statement, and all DML returns 1792.

The absence of InnoDB-style gap/next-key locks in RR is an intentional concurrency
design choice. Such locks can block concurrent inserts into scanned index ranges,
increase lock contention, and introduce deadlock cycles involving range locks
and inserts. wodenbase instead combines MVCC transaction snapshots for stable
consistent reads with locks on actual heap rows and unique keys for writes and
constraint enforcement. This design avoids gap-lock overhead and the deadlock
patterns caused by those locks, favoring concurrency without locking index gaps.
Row-lock and unique-key-lock conflicts can still cause waits and deadlocks.

RR does not use row locks to prevent phantoms, nor does it automatically serialize the "read A, read B, then write different records" write-skew pattern. Workloads that depend on range invariants should use `SERIALIZABLE`, explicitly lock a summary row, or enforce the constraint as a UNIQUE/FK/CHECK constraint the database can atomically check.

Under `SERIALIZABLE`, table S and the IX needed for writes merge into SIX; requesting S from IX in the reverse direction also merges into SIX. The upgrade must re-check the other holders — S must not be treated as implicitly including IX. When two transactions first read the same table and then write different rows, the upgrades wait or go through deadlock/timeout handling; neither can bypass the other's S. See [Current Explicit Boundaries](#current-explicit-boundaries) for table-lock granularity and the boundaries around system tables and temporary tables.

A multi-statement `SERIALIZABLE` transaction protects persistent tables read
by a materialized CTE or a scalar subquery in `INSERT ... VALUES`. Locking
reads and the predicates of UPDATE and DELETE also require table S, including
when the search finds no rows. Writing a protected table combines S with IX
to form SIX. Even unrelated keys can therefore contend. A plain append does
not require S solely because the table is an INSERT destination.

## Lock Hierarchy and Compatibility

### Metadata Locks (MDL)

MDL protects `GLOBAL`, `SCHEMA`, `TABLE`, `FUNCTION`, `PROCEDURE`, `TRIGGER`, `EVENT`, and `COMMIT` objects. The main modes are:

- `SHARED_READ`: ordinary reads.
- `SHARED_WRITE`: allows ordinary concurrent DML.
- `SHARED_NO_WRITE`: reads allowed, writes blocked; used by `LOCK TABLES ... READ`.
- `SHARED_UPGRADABLE`: a shared mode that can be upgraded.
- `SHARED_NO_READ_WRITE`, `EXCLUSIVE`: block both reads and writes; used by DDL and explicit write table locks.
- `INTENTION_EXCLUSIVE`: global/hierarchical intention.

MDL tickets have three durations: `STATEMENT`, `TRANSACTION`, and `EXPLICIT`. Ordinary object MDL in an explicit transaction is retained until COMMIT/ROLLBACK; autocommit statements usually release it at end of statement; `LOCK TABLES` holds until `UNLOCK TABLES`, a new explicit transaction boundary, or connection close.

MDL uses its own ticket queues and does not enter the wait-for graph of the transaction data locks below; its waits are governed by `lock_wait_timeout`.

### Table-Level Data Locks

Transactional data locks support `IS`, `IX`, `S`, `SIX`, and `X`. DML/`FOR UPDATE` uses IX, `FOR SHARE` uses IS, and a plain `SERIALIZABLE` SELECT uses S. DDL mainly takes MDL X first and confirms in the storage layer that there are no active table data-lock holders.

Compatibility matrix (✓ means the modes can coexist):

| Held / Requested | IS | IX | S | SIX | X |
| --- | :---: | :---: | :---: | :---: | :---: |
| IS | ✓ | ✓ | ✓ | ✓ |  |
| IX | ✓ | ✓ |  |  |  |
| S | ✓ |  | ✓ |  |  |
| SIX | ✓ |  |  |  |  |
| X |  |  |  |  |  |

### Row Locks

A row resource is identified by `(storage/table id, RowId)` with modes S/X:

| Held / Requested | S | X |
| --- | :---: | :---: |
| S | ✓ |  |
| X |  |  |

Re-acquiring a held lock within the same transaction is idempotent. An S→X upgrade completes immediately only when the requester is the sole S owner; otherwise it must wait for all other S owners. The wait-for graph retains all blockers, never just the first owner.

### Unique-Key Locks

A unique-key resource is identified by `(table id, normalized index name, logical IndexKey)` and always uses mode X. It protects the unique-key reservation that has not yet become a stable index fact and is a distinct resource from the heap row lock; it is released when its holder commits, rolls back, or finishes XA. A reservation left behind by an already-finalized transaction can be cleaned up safely, while an `Active`/`Prepared` owner must be waited on.

### Explicit Table Locks and User Locks

`LOCK TABLES t READ` maps to explicit-duration MDL `SHARED_NO_WRITE`, `WRITE` maps to `EXCLUSIVE`, and an allow-list of tables/aliases accessible to the current session is established. It implicitly commits any existing transaction first; accessing an undeclared table inside the locked region returns 1100, and writing while holding a READ lock returns 1099. `UNLOCK TABLES` releases the explicit MDL and performs the necessary transaction boundary.

`GET_LOCK()`/`RELEASE_LOCK()` are separate in-process, connection-level named user locks: they allow reentrancy within the same connection, are released according to the reentrancy count, and are reclaimed when the connection closes. They are not part of MVCC, MDL, or the transactional data locks, are not released automatically by ordinary COMMIT/ROLLBACK, and do not participate in the transaction deadlock graph.

## Locking Reads, Wait Strategies, and Deadlocks

`SELECT ... FOR UPDATE` takes row X and `FOR SHARE` takes row S, with support for:

- Default wait: wait for conflicting locks to be released, subject to the session timeout and cancellation.
- `NOWAIT`: a single attempt; a conflict immediately returns 3572/HY000 and no long-lived wait is created.
- `SKIP LOCKED`: skips rows currently conflicting with other transactions and returns only the subset that was locked successfully. It suits task queues and does not provide a fully consistent result.

Lock clauses in expression subqueries apply to their own sources. The same
wait policy applies when an IN subquery could otherwise supply index keys.
A self-join can refer to a single physical row through several aliases.
Paging with `SKIP LOCKED` retains a lock needed by any selected lock target.

For single-table aggregates, grouping and DISTINCT, locking precedes result
paging. For example, `SELECT SUM(amount) FROM invoice LIMIT 1 FOR UPDATE`
locks the inputs to the sum. `LIMIT 0` returns no rows without locking input
rows. A conflicting input can cause `NOWAIT` to fail or be excluded by
`SKIP LOCKED`. Grouped locking queries require repeatable input predicates.
See also [lock requests in EXPLAIN](statement/query/explain.md#locking-reads).

For a locking window query, wodenbase locks the contributing base rows
before computing frames. A final `LIMIT` may therefore return fewer rows
than the statement locks. `SKIP LOCKED` removes conflicting inputs before
ranking and aggregation. `NOWAIT` applies even when a conflicting row lies
outside the final page. Supported joins can use `NATURAL` or `USING`.
Merged output columns do not merge the underlying lock targets. Sources
without an identifiable base row, including lateral table functions, are
rejected on this path. Locking window queries require a repeatable
WHERE and JOIN predicate. Sampling, predicates with volatile functions
or nested subqueries, and EXPLAIN ANALYZE of a locking window are
rejected with error 1235.

Deadlock detection covers transactional row, table, and unique-key locks.
A table wait can depend on several incompatible holders. The detector checks
the effective request mode, including upgrades, against live holders before
choosing a victim.
A detected deadlock returns 1213/40001; retry the transaction. MDL has separate
wait handling.

`innodb_deadlock_detect` (alias `wb_deadlock_detect`) is a dynamic GLOBAL
boolean, default `ON`. Both names control the same detector for all sessions,
including transactions and lock waits that already exist:

```sql
SELECT @@global.innodb_deadlock_detect, @@global.wb_deadlock_detect;
SET GLOBAL innodb_deadlock_detect = OFF;
SET GLOBAL wb_deadlock_detect = ON;
```

With detection `OFF`, transactional locks still enforce their normal conflict
and FIFO rules, but wait-for cycles are not checked and do not produce 1213.
Such waits end through lock-wait timeout, cancellation, or a lock release.
Wait diagnostics remain available in `performance_schema.data_lock_waits`.
Re-enabling detection preserves existing wait dependencies and checks them on
the next lock-acquisition retry; setting the variable itself does not choose or
roll back a victim. MDL deadlock detection is independent and remains enabled.
`NOWAIT`, `SKIP LOCKED`, and lock-wait timeout settings retain their behavior.

Data-lock waits of ordinary SQL sessions are governed by `innodb_lock_wait_timeout`, default 50 seconds; the direct storage API falls back to `WB_LOCK_WAIT_MS`, default 30000 ms, when no session override is installed. MDL uses `lock_wait_timeout`, default 31536000 seconds. Cancellation/KILL is checked between short wait slices, so it never has to wait for the full timeout.

A 1213 deadlock rolls back and ends the current transaction. A 1205 lock timeout or 1317 query interruption rolls back the current statement in an explicit transaction; earlier successful statements remain pending. An autocommit statement failure ends its implicit transaction. A 3572 NOWAIT failure only rolls back the current statement and is not one of the transaction-terminating errors above.

## Savepoints, Statement Atomicity, and XA

A DML error in an explicit transaction rolls back that statement and releases
its newly acquired row and unique-key locks. Transaction-duration table
intention locks and MDL remain until transaction end. An autocommit statement
error rolls back its implicit transaction. Deadlocks end the transaction as
described above.

`ROLLBACK TO SAVEPOINT` undoes later data changes and later savepoints, but
ordinary row, unique-key, and table locks remain until transaction end.
Savepoints do not shorten the hold time of hot row locks. `RELEASE SAVEPOINT`
removes only the named savepoint; later savepoints remain valid.

`XA PREPARE` keeps row, unique-key, table, and transaction-duration metadata
locks until `XA COMMIT` or `XA ROLLBACK`. Prepared state and the required lock
set survive recovery. Required binlog intent is also retained; restarting with
binary logging disabled does not silently discard it.

## Undo Retention, Purge, and Space Reclamation

`wb_undo_retention_ms=0` disables an extra time-travel window; it does not
disable undo. Active writes, prepared transactions, and consistent snapshots
still retain the versions required for rollback and visibility. Long-running
readers can delay cleanup and increase storage use.

Time travel uses the contiguous prefix of visible commits in commit sequence
number (SCN) order. If an earlier SCN has a later commit timestamp, later SCNs
also remain outside the snapshot until that time. Recovery and purge preserve
undo across this boundary. A registered historical reader pins its required
versions even when its target ages out or an administrator disables retention.
Releasing the reader lets a subsequent purge reclaim those versions.

Purge reclaims eligible old versions and large values only after they are no
longer needed. Segment compaction can reclaim partially used space. Eviction
from the in-memory undo cache does not itself remove retained history from disk.
An unavailable required version returns `WB_ER_SNAPSHOT_TOO_OLD`
(50043/HY000); corruption returns an explicit error rather than a current value
in place of an old one.

After a persistent user heap is reopened, ordinary single-row and batched
inserts incrementally look for slots already freed by purge. This uses the
existing page slot directories and requires no extra file or startup scan.
The search has a per-call page budget and can add reads to the first writes
after reopening. Batched inserts coalesce consecutive reads. Cold ranges
without free slots can be checked without populating the buffer pool, using
up to 1 MiB of optional storage scratch per writer. When that memory is
unavailable, discovery continues through the buffer pool with the same
search budget. Inserts recheck space under the page latch and may still
extend the heap, for example when holes are sparse or the new rows are wider.
Reusing space within the heap does not shorten the file. To return space to
the filesystem, see [OPTIMIZE TABLE](statement/admin/optimize-table.md).

The commonly used parameters follow. Unless stated otherwise, `0` means no limit:

| Parameter | Default | Purpose |
| --- | ---: | --- |
| `wb_undo_retention_ms` | 0 | Extra historical window retained beyond the normal safety horizon; also the `FOR SYSTEM_TIME` window |
| `wb_undo_segment_bytes` | 64 MiB | Target size of a single undo segment |
| `wb_undo_buffer_bytes` | 1 MiB | Frame buffer per write shard; 0 means write-through |
| `wb_undo_purge_interval_ms` | 1000 | Background purge period |
| `wb_undo_purge_batch_records` | 4096 | Maximum number of records cleaned per batch |
| `wb_undo_mem_cache_limit` | 64 MiB | Cap of the resident payload cache; payloads are evicted in batches of one eighth of the cap, so the cap is soft by one batch; the metadata floor is non-evictable, cold payloads are read from disk |
| `wb_undo_txn_max_bytes` | 0 | Logical undo cap per transaction; exceeding it returns 50021 |
| `wb_undo_tablespace_max_bytes` | 0 | Shared disk pressure threshold |
| `wb_undo_retention_guarantee` | 0 | When 1, the disk threshold is a retention guarantee; failed admission returns 50020 |
| `wb_undo_disk_cap_softfail_warn` | 0 | Whether crossing the disk threshold issues a warning when the guarantee is off |

The resident undo catalog reserves allocation capacity with the unified memory governor. When the payload cache exceeds its limit, it evicts already-persisted before images first; when non-reclaimable memory needed by metadata and rollback cannot be admitted within the relevant operational or compensation hard budget, 1037/HY001 is returned. `WB_MEMORY_TARGET` sizes working sets and is not a hard allocation ceiling.

## Diagnostics and Troubleshooting

### Inspecting Transactions and Blocking Chains

If transaction admission is exhausted, start with a fresh autocommit connection:

```sql
SHOW FULL PROCESSLIST;
KILL CONNECTION <blocking_connection_id>;
```

These management statements remain available without a transaction admission
permit. A SELECT from `information_schema.innodb_trx` or the lock views below
can itself wait for admission; a diagnostic timeout does not establish that
KILL is blocked. Use the views for detailed snapshots after relieving saturation.

```sql
SELECT trx_id, trx_state, trx_started, trx_wait_started,
       trx_requested_lock_id, trx_mysql_thread_id
FROM information_schema.innodb_trx
ORDER BY trx_started;

SELECT requesting_trx_id, requested_lock_id,
       blocking_trx_id, blocking_lock_id
FROM information_schema.innodb_lock_waits;

SELECT engine_transaction_id, thread_id, object_schema, object_name,
       index_name, lock_type, lock_mode, lock_status, lock_data
FROM performance_schema.data_locks
ORDER BY engine_transaction_id, object_schema, object_name;

SELECT *
FROM performance_schema.data_lock_waits;
```

`performance_schema.data_locks` reports `ENGINE='WB'`. Row locks appear as heap `RECORD` with `INDEX_NAME` NULL and `LOCK_DATA` as the physical `page:slot`; unique-key reservations report the corresponding index name. `ENGINE_TRANSACTION_ID` is the real storage-transaction identity, and the PFS producer then maps `THREAD_ID` through the session registry.

Treat `ENGINE_LOCK_ID` as an opaque identifier scoped to the running instance.
Separate unique keys on the same index have separate IDs. An upgrade can
show a GRANTED row and a WAITING request with different IDs. Join
`REQUESTING_ENGINE_LOCK_ID` to the waiting request and `BLOCKING_ENGINE_LOCK_ID`
to the blocking resource. Each incompatible table holder contributes an edge.

### Inspecting MDL

```sql
SELECT object_type, object_schema, object_name,
       lock_type, lock_duration, lock_status,
       owner_thread_id, source
FROM performance_schema.metadata_locks
WHERE lock_status IN ('GRANTED', 'PENDING')
ORDER BY object_type, object_schema, object_name, lock_status;
```

When a DDL waits for a long time, check transaction-duration MDL, explicit `LOCK TABLES`, and long-running transactions together, not just the row-lock tables.

### Inspecting Undo and Overall State

```sql
SELECT txn_id, table_id, record_count, UNDO_BYTES,
       chain_depth, oldest_created_unix_ms
FROM information_schema.WB_UNDO_HISTORY
ORDER BY record_count DESC;

SHOW ENGINE WB STATUS;
SHOW GLOBAL STATUS LIKE 'Innodb_row_lock%';
SHOW GLOBAL STATUS LIKE 'Table_locks%';
SHOW WB MEMORY;
```

The `SHOW ENGINE WB STATUS` report summarizes transactions, locks and undo.
Exact metric names below are available in `information_schema.WB_ENGINE_STATUS`:

- `active_transactions`, `oldest_snapshot_scn`, `oldest_active_txn_ms`;
- `lock_waits`, `active_lock_waits`, `oldest_lock_wait_ms`, `deadlocks`, `lock_wait_histogram_ms`;
- `row_s_lock_acquires`, `row_x_lock_acquires`, `lock_upgrades`, `lock_upgrade_failures`, `table_lock_acquires`;
- `undo_disk_bytes`, `undo_resident_bytes`, `undo_evicted_records`, `undo_largest_txn_id`, `undo_largest_txn_bytes`, `undo_retention_pressure`, `undo_purge_*`;
- `snapshot_too_old_count`, `index_page_max_trx_shortcut_hits`, `index_page_max_trx_shortcut_misses`.

Setting `WB_LOCK_DIAGNOSTICS=1` at startup makes 1205 timeout logs include active transactions, lock counts, wait-for edges, and a row-FIFO summary. `WB_MAX_LOCKS=N` caps the instance-wide number of row + unique-key locks, default 0 (unlimited); exceeding it returns 1206, and table/MDL tickets do not count toward the cap.

The capacity check applies to point writes, batches, unique-key reservations,
`NOWAIT` and `SKIP LOCKED`. Distinct physical row resources count once even
when several readers share them. Reentry and upgrades do not consume another
slot. A compressed range counts each reserved key. A restart with a lower
limit preserves all recovered prepared locks and refuses new allocations
until enough capacity is available. The limit counts resources, so it does
not bound the bytes used by holder lists or waiter queues.

Acquisition counters include sharded grants. Reentry does not count as a
new grant. A successful row S-to-X conversion increments `lock_upgrades`.
The live lock tables show current state, while these counters accumulate.

## Common Concurrency Patterns

### Non-Blocking Consistent Read

```sql
-- session A
START TRANSACTION;
UPDATE account SET balance = balance - 10 WHERE id = 1;

-- session B (default RC)
SELECT balance FROM account WHERE id = 1;
-- Does not wait on A's X lock; reads the pre-update committed value via undo.
```

### Safely Claiming Queue Tasks

```sql
START TRANSACTION;
SELECT id, payload
FROM jobs
WHERE state = 'ready'
ORDER BY id
LIMIT 1
FOR UPDATE SKIP LOCKED;

UPDATE jobs SET state = 'running' WHERE id = ?;
COMMIT;
```

Multiple workers do not wait on each other, but any given SELECT may skip locked rows, so the application must not interpret the result as a global snapshot of the queue.

### RR Ranges Do Not Block Inserts

```sql
SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ;
START TRANSACTION;
SELECT * FROM booking WHERE room_id = 7 AND day = '2026-09-01';
-- Repeated queries within this snapshot are stable, but no gap lock stops
-- another transaction from inserting a matching row.
```

When "no rows found" must itself exclude concurrent inserts, use `SERIALIZABLE` (accepting whole-table write blocking), lock a stable business mutex/summary row, or use a UNIQUE constraint so the race is arbitrated by the unique-key lock.

## Current Explicit Boundaries

- RR is snapshot isolation and does not aim for gap/next-key lock compatibility with InnoDB RR.
- Multi-statement `SERIALIZABLE` transactions use persistent user-table-level S/IX concurrency control, which is coarse-grained; system tables and session temporary tables do not take this S, and an autocommit single read-only statement does not establish a cross-statement table S either. S and IX merge automatically into SIX, and conflicts are checked against the merged mode.
- Row locks lock heap rows, not index records; there are no record+gap, insert-intention-gap, or similar modes.
- MDL, transaction data locks, `LOCK TABLES`, and `GET_LOCK` are distinct subsystems; their diagnostics and release boundaries must not be mixed.
- Undo retention is a time-window target, not an unlimited-history promise for arbitrarily slow queries; resource caps, purge that has already run, and the baseline created when retention is enabled from 0 can all make older targets fail explicitly.
- The lock tables and wait structures are in-process concurrency state; only the lock set needed by XA PREPARE is written to WAL and rebuilt during recovery. Ordinary crash recovery first processes incomplete transactions with WAL/undo and only then accepts connections.
