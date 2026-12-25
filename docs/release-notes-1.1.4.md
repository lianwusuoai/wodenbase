# wodenbase 1.1.4

Released on December 22, 2026. See the
[official release](https://github.com/yzsind/wodenbase/releases/tag/v1.1.4)
for downloads. The release tag identifies the packaged source revision.

These notes cover changes since [1.1.3](release-notes-1.1.3.md), including
the merge of `main` at `4e2c4404`. The MySQL compatibility baseline remains
**8.0.46**. See the [source comparison](https://github.com/yzsind/wodenbase/compare/v1.1.3...v1.1.4).

This update adds SQL error locations and character set support in `JSON_TABLE`.
The optimizer can reduce work for [indexed MIN and MAX joins](#indexed-min-and-max-joins),
ordered queries with small limits and filtered vector searches. `DELETE`
rechecks rows replaced by concurrent transactions, and time travel preserves
retained history across restarts.

**Before upgrading**, check [persisted expressions and replication filters](#moving-from-113-to-114).
The recorded storage formats are unchanged, but the server can refuse to open
data that disagrees with corrected SQL expressions.

## Downloads

| Platform | GitHub | China download acceleration |
| --- | --- | --- |
| macOS Apple Silicon | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.4/wodenbase-1.1.4-macos-arm64.tar.gz) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.4/wodenbase-1.1.4-macos-arm64.tar.gz) |
| Linux x86_64 (glibc 2.17+) | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.4/wodenbase-1.1.4-linux-x86_64.tar.gz) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.4/wodenbase-1.1.4-linux-x86_64.tar.gz) |
| Linux ARM64 (glibc 2.17+) | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.4/wodenbase-1.1.4-linux-arm64.tar.gz) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.4/wodenbase-1.1.4-linux-arm64.tar.gz) |
| Windows x64 | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.4/wodenbase-1.1.4-windows-x86_64.zip) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.4/wodenbase-1.1.4-windows-x86_64.zip) |
| Build information | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.4/wodenbase-1.1.4-build-info.json) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.4/wodenbase-1.1.4-build-info.json) |
| SHA-256 checksums | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.4/SHA256SUMS) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.4/SHA256SUMS) |

Verify the selected archive against `SHA256SUMS` before extracting it.

## New features and diagnostics

- **SQL error locations.** Syntax errors can identify the line and Unicode
  column in the original SQL, including the full text of a MySQL batch.
  Write errors and warnings can identify the input row and target column.
  [GET DIAGNOSTICS](statement/programmatic/get-diagnostics.md) exposes known
  schema, table, column and constraint names to stored programs.
- **Structured REST and MCP diagnostics.** [REST](rest-api.md) and [MCP](mcp.md)
  clients can use `statement_index` and optional `details` fields to locate
  the failing SQL item, highlight its UTF-8 byte range or identify an object.
  Use `mysql_errno` and `sqlstate` to classify conditions. Error and warning
  summaries omit input values, SQL excerpts and custom `SIGNAL` text.
  Explicit query results such as `SHOW WARNINGS` can still contain sensitive
  values. See [diagnostic details](error-codes.md#diagnostic-details).
- **JSON_TABLE columns.** Character columns accept `CHARACTER SET` and
  `COLLATE`, including in nested paths. Derived tables and views preserve
  the declared collation. A branch of a set operation can now join
  [JSON_TABLE](json-table.md) to a preceding table and evaluate the JSON
  document for each input row.
- **Execution plans.** Traditional `EXPLAIN` reports base-table index access
  for eligible derived joins and lists the derived producer separately.
  For filtered approximate nearest-neighbor searches, `Extra` identifies
  both the vector index and the scalar prefilter index when used.
  `FORMAT=TREE` also shows the scalar input row count.

## Performance improvements

### Query planning and execution

- **TopK pushdown.** For `ORDER BY ... LIMIT` queries that filter and sort
  only on the leftmost table, the optimizer can select the first
  `OFFSET + LIMIT` rows before a chain of `LEFT JOIN` lookups. Each lookup
  must use equality on a complete unique key with compatible comparison
  semantics. The final `LIMIT` applies the offset once, after the joins.
- **Late materialization.** For small pages from wide heap tables, vectorized
  `TopK` can read just the filter columns, sort keys and row addresses, then
  fetch the remaining columns only for the selected rows using the same
  statement snapshot. This works even without a primary key. In
  `EXPLAIN ANALYZE`, `deferred_sort_rows` on the `TopK` node counts these
  row fetches.
- Derived joins retain parameter types and index hints during planning.
  For eligible `LEFT JOIN` queries with an unordered `LIMIT`, the optimizer
  can filter the preserved input, trim unused columns and materialize at most
  `OFFSET + LIMIT` driver rows. The final limit stays above the joins to
  handle multiple matches. An unused join can be removed when a complete
  unique or grouping key proves that each input row has at most one match.
- Eligible `DATEDIFF` comparisons against `NOW()` or `CURDATE()` can discard
  rows before later joins. Each execution binds the clock in the session
  time zone. The original predicate handles invalid dates and warnings.
- Forward and reverse index range scans can stop after enough visible rows
  pass all filters. Repeated batches of exact unique-index lookups can reuse
  key-to-row mappings within a 256 KiB per-index budget. The executor still
  checks row visibility and remaining predicates.
- Vectorized heap scans specialize signed-integer projections. Fixed-width
  sorts reserve memory in batches within the sort and query budgets, and
  streaming `DISTINCT` reuses key buffers to avoid copying each new key.
- A prepared `DELETE` with a positive literal `LIMIT` can use a single
  index lookup when equality on a complete unique key covers the entire
  predicate and the statement has no `ORDER BY` or `RETURNING`. The regular
  limit evaluator handles `LIMIT 0` and `LIMIT ?` on each execution.

In a December 22, 2026 test of a three-table query with `LIMIT 8`, TopK
pushdown reduced the number of rows entering the joins from 84,233 to 8.
With both optimizations enabled, median latency fell
from 1,491 ms (`077ab87a`) to 43 ms (`92442697`) with the same SQL, indexes
and results. This comparison used 11 timed runs on one connection after
two warmups, 95,751 rows per table and Rust 1.95.0 release builds with
default features on Ubuntu 24.04 x86-64 (Xeon Platinum 8369B, 16 vCPUs).

See [sorting and LIMIT](optimizer-and-operators.md#sorting-and-limit) for
eligibility rules. Use `ORDER BY` with a unique tie-breaker for stable pagination.

### Indexed MIN and MAX joins

- [PR #428](https://github.com/yzsind/wodenbase/pull/428) lets eligible
  autocommit queries find rows tied for a minimum or maximum in one bounded
  index scan. The table and its derived aggregate must share an
  equality-constrained index prefix and join on all grouping keys and the
  signed integer extremum. The operator keeps all ties, excludes NULL
  equality keys and can use another minimum or maximum to narrow the set of
  tied rows. An optional left join can look up a row by unique key.
- Repeated derived joins can reuse parsed SQL and column metadata. Within one
  snapshot, the executor can reuse the location of a unique index endpoint
  after rechecking the visible row and key. Only proven single-row lookups
  qualify for point-read scheduling. Protocol commands, capabilities and
  packet layouts are unchanged.
- Look for `Bounded index extremum join` in TREE or JSON `EXPLAIN ANALYZE`.
  Static `EXPLAIN` shows the general plan, which also handles unsupported
  expressions, large candidate sets and insufficient memory. See the
  [optimizer guide](optimizer-and-operators.md#aggregation-selection).

### Vector search

- The planner estimates the size of a partial HNSW index from its predicate.
  When the query implies that predicate, the planner can choose the smaller
  partial index over a full index on the same column.
- Unquantized `FLOAT16` and `BFLOAT16` HNSW bulk builds can construct the
  graph in parallel when memory permits. Searches can cache typed vectors
  and squared norms, then score four cosine candidates together. Each
  candidate keeps the original accumulation order and precision. Exact
  reranking and visibility checks still apply.

See [vector indexes](vector-indexes.md) for memory limits and plan selection.
The `HNSW_EF` and `IVF_NPROBE` query hints opt into approximate search.
Use session settings to tune effort while retaining automatic exact selection
for selective filters.

### Concurrency and memory

- Nonlocking reads on worker threads can inspect lock waits even when all
  transaction permits are busy. Locking reads and reads in a `SERIALIZABLE`
  transaction still require admission. Workload limits remain in effect.
- Streaming results release the statement execution permit before delivery.
  Idle cursors leave capacity for other queries between fetches. Workload
  accounting tracks all streams in a multi-result response until the last
  one finishes, or records cancellation if a stream closes early.
- The scheduler can estimate the cost of simple `information_schema.COLUMNS`
  queries from a known system table's column count or a bounded column-name
  filter on the MySQL catalog. Unbounded scans keep the conservative
  estimate. Filters and privilege checks still apply.
- Automatic connection worker sizing now uses four times the available CPU
  parallelism, bounded to 16–64 workers. Explicit `WB_TOKIO_WORKERS` settings
  up to 1024 remain valid. Linux builds with `fast-alloc` request that the
  kernel disable transparent huge pages for the server process by default.
- Under memory pressure, worker threads reclaim unused heap memory, the
  server limits new `LOW` priority work and speculative scan prefetch pauses.
  Recovery sizes heap and index redo worker pools using available memory
  and can fall back to serial replay. See [resource management](configuration-resources.md)
  for the new `information_schema.WB_ENGINE_STATUS` counters.

## SQL and MySQL compatibility fixes

- A base table and a derived table can share an alias when visible column
  names disambiguate references. Ambiguous columns raise error 1052.
  Direct derived-column references preserve the derived table alias and
  report the correct label and origin in [MySQL metadata](mysql80-compatibility.md).
- Binary prepared statements preserve valid `DECIMAL` parameters through
  65 digits of precision and 30 fractional digits. Numeric [ENUM and SET](data-types.md)
  assignments convert decimal inputs through `DOUBLE` before truncation.
  For `ENUM('a','b','2.9')`, numeric `2.9` selects `'b'`, while the string
  `'2.9'` selects the third member by name.
- [UPDATE](statement/dml/update.md) conversion diagnostics use one-based
  input positions. Ordered updates count in update order. Unordered scans
  can count examined rows rejected by a residual filter.
- **Concurrent deletes.** If another transaction replaces a candidate row
  under the same non-NULL unique key, a single-table `DELETE` on an
  unpartitioned table rechecks the replacement against the full `WHERE`
  clause. This applies to text and prepared statements, including searches
  on a composite key prefix. `DELETE ... ORDER BY ... LIMIT` rechecks the
  order before deleting rows. Only successful deletions count toward
  `LIMIT` and the affected-row count. A missing key remains available for
  insertion. See [current reads](mvcc-and-locking.md#consistent-and-current-reads).
- Temporal [DECIMAL casts](function/conversion-charset/cast.md) preserve
  microseconds, and `FLOAT` conversion uses the stored single-precision
  value. Fractional date arithmetic retains its numeric temporal value
  with string inputs. `YEARWEEK` corrects year-zero calculations, and
  `CHAR` pads each argument to complete code units for UCS2, UTF16,
  UTF16LE and UTF32.
- `GRAPH_TABLE` accepts seed rows from compiled and streaming queries.
- Creating or renaming a column with an empty name now raises error 1166
  before changing the catalog.

## Recovery, replication and operations

- **Time travel.** Ordinary writable restarts apply persisted
  `wb_undo_retention_ms` before recovering undo. A sparse commit-time index
  lets snapshot lookups skip blocks of commits. Queries, recovery and purge
  use the same commit sequence boundary. Active readers retain the versions
  they need. Offline time counts toward expiry. Increasing retention cannot
  restore purged history. See [time travel](time-travel.md).
- **WAL recovery.** Startup checks segment continuity, zero-length files and
  increasing record LSNs. Surviving commit records or durable replica progress
  can reveal a missing WAL tail. Loss of an entire suffix can still go
  undetected if no independent evidence survives. See [WAL recovery checks](wal-durability.md).
- **Replication.** After a [native replica](native-replication.md) replays
  table or partition definitions and is promoted, writes using stale
  definitions fail with error 1412. Retry the transaction with the current
  definition. MySQL receiver wildcard filters now decode escaped literals
  once. Sequence synchronization rejects misplaced UUID separators.
- **Scheduled events.** The scheduler persists `LAST_EXECUTED` before
  running the [event body](statement/programmatic/create-event.md).
  A failed write prevents execution. After a crash, a claimed occurrence
  can be skipped or partly applied and will not be retried. Make event
  bodies idempotent where needed.
- **Windows TLS.** The server initializes the TLS provider's random source
  before reporting readiness. Initialization can overlap recovery, and a
  failure stops startup.

### Native replication and configuration guidance

The [native replication guide](native-replication.md#status-and-administration)
clarifies existing behavior and operational risks.

- **Pause or detach.** `STOP WB REPLICATION` preserves the endpoint and
  progress. `RESET WB REPLICATION` clears both and leaves a replica read-only.
  To keep it detached, remove the startup source before restarting.
  With a source configured and progress missing, startup can replace local
  data with a new base backup even when `WB_REPL_AUTO_START=OFF`.
- **Reseed and verify replay.** `START WB REPLICATION FORCE_RESYNC` probes
  the source before requesting a restart that disconnects clients and
  replaces local data. After seeding, verify that `Durable_Applied_LSN`
  reaches a later durable source position before promotion. For fresh reads,
  wait for the target position before opening a new snapshot.
- **[Planned switchover](native-replication.md#planned-switchover).**
  Use strict durability on both nodes. Choose one promotion candidate
  and verify the old primary's fence, timeline and
  durable position before switching. Confirm the new primary before demoting
  the old one. Forced promotion requires external isolation of the old
  primary and can lose unreplicated writes. Semi-synchronous commits can
  succeed with too few acknowledgments, so check the degraded and timeout
  counters in `SHOW WB MASTER STATUS`.
- **Configuration scope.** Set [durability](mvcc-and-locking.md#commit-visibility)
  with `WB_DURABILITY` at startup. The read-only variable
  `innodb_flush_log_at_trx_commit` reports the active mode. Changing global
  [`vector_result_format`](vector-indexes.md#displaying-vectors-in-sql-clients)
  affects new and reset sessions. Existing sessions keep their setting, and
  binary prepared results retain native vectors.

## Validation and distribution

All four platform packages use profile-guided optimization (PGO) for the
server, CLI, backup launcher and their Rust dependencies. Builds use the
pinned Rust 1.95.0 toolchain and the existing release profile, with isolated
training on a general SQL application workload.

Each archive contains one top-level directory with the server, CLI, backup
launcher, runtime README and license materials. Linux archives include the
systemd installer; Windows includes the native service installer. Linux
x86_64 and ARM64 packages are built on the designated Ubuntu x86_64 test
server for glibc 2.17 or newer. ARM64 runtime checks use user-mode emulation.
macOS ARM64 and Windows x64 packages are built and checked on native platforms.

The build information file records source identity, compiler and PGO settings,
archive contents and package validation. GitHub and the OSS China acceleration
links serve identical files. Existing dated performance reports retain their
original revisions and measurement scope.

## Moving from 1.1.3 to 1.1.4

The [format registry](storage-format-versions.md) matches 1.1.3, including
catalog **80**, WAL **45**, backup bundle **4** and native replication
protocol **5**.

1. **Prepare a rollback copy.** Finish pending DDL and recovery. Stop MySQL
   replication channels with the original build. Take and verify a full
   backup, retain the original binary, configuration and keys, and rehearse
   the upgrade on a separate copy.
2. **Check persisted expressions.** Review generated columns, functional
   and partial indexes, enforced checks and partition definitions. Look for
   `CAST AS DECIMAL`, date arithmetic, `YEARWEEK`, `CHAR` with the affected
   character sets and `DECIMAL` generated columns that depend on `FLOAT`.
   The server validates affected data each time it opens a persistent
   database, which can extend startup. If it finds a mismatch, preserve
   the directory and follow the
   [migration procedure](changing-versions.md#persisted-expression-migration).
   If only indexes are affected, save their definitions and settings, drop
   them with the old build and recreate them with the new build. Other cases
   can require exporting base columns with the old build and reloading them
   into a fresh schema. Check uniqueness and run `CHECK TABLE ... EXTENDED`.
3. **Verify replication before resuming.** On the new build, re-enter escaped
   `REPLICATE_WILD_DO_TABLE` and `REPLICATE_WILD_IGNORE_TABLE` patterns.
   Existing settings are preserved as stored. Inspect `SHOW REPLICA STATUS`
   and test representative table names. Re-seed if earlier filters omitted
   required data. Keep native peers using affected expressions on matching
   builds.
4. **Check applications before switching writers.** Verify representative
   results, prepared statement metadata, diagnostic handling, historical
   reads and memory use. For rollback of affected objects, restore the
   verified pre-upgrade backup and transfer later changes logically.
