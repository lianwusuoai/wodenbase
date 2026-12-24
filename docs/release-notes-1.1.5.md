# wodenbase 1.1.5

Released on December 24, 2026. See the
[official release](https://github.com/yzsind/wodenbase/releases/tag/v1.1.5)
for downloads. The release tag identifies the packaged source revision.

These notes cover changes since [1.1.4](release-notes-1.1.4.md), including
`main` at revision `9f98e43d`. The MySQL compatibility baseline remains
**8.0.46**. See the [source comparison](https://github.com/yzsind/wodenbase/compare/v1.1.4...v1.1.5).

This update adds a window aggregation precision setting, reduces repeated
query preparation and derived-table work, and extends indexed `MIN`/`MAX`
execution to more prepared and transactional reads. It also corrects MySQL
result metadata, snapshot index reads, strict conversion handling and recovery
edge cases.

**Before upgrading**, review [configuration and SQL behavior changes](#moving-from-114-to-115).
Recorded physical format versions match 1.1.4. SQL corrections can still affect
application results and persisted expressions.

## Downloads

| Platform | GitHub | China download acceleration |
| --- | --- | --- |
| macOS Apple Silicon | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-macos-arm64.tar.gz) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-macos-arm64.tar.gz) |
| Linux x86_64 (glibc 2.17+) | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-linux-x86_64.tar.gz) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-linux-x86_64.tar.gz) |
| Linux ARM64 (glibc 2.17+) | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-linux-arm64.tar.gz) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-linux-arm64.tar.gz) |
| Windows x64 | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-windows-x86_64.zip) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-windows-x86_64.zip) |
| Build information | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-build-info.json) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-build-info.json) |
| SHA-256 checksums | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/SHA256SUMS) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/SHA256SUMS) |

Verify the selected archive against `SHA256SUMS` before extracting it.

## New features

### Window aggregation precision control

The dynamic GLOBAL/SESSION boolean `windowing_use_high_precision` defaults to
`ON`. With `OFF`, eligible moving frames can update floating-point `SUM`, `AVG`,
variance and standard deviation by removing outgoing values and adding incoming
ones. This reduces repeated work for wide frames. Floating-point cancellation
can change results, so leave the default enabled when that tradeoff is unwanted.
Exact numeric sums and averages retain their existing arithmetic.

Use a session setting or override one SELECT with a hint:

```sql
SELECT /*+ SET_VAR(windowing_use_high_precision=OFF) */
       SUM(reading) OVER (
         ORDER BY id ROWS BETWEEN 100 PRECEDING AND CURRENT ROW
       ) AS moving_sum
FROM measurements;
```

The hint restores the session value after execution, including on error.
Invalid window precision hint values produce a warning and are ignored.
See [SET_VAR](hints.md#72-set_varnamevalue) and
[system variable compatibility](mysql80-compatibility.md#5-set-and-system-variables).

## Performance improvements

### Repeated queries and prepared statements

- Eligible UTF-8 text SELECTs reuse parser-verified templates and compiled
  execution paths. Source warnings and error locations remain tied to the
  original SQL. Text literal templates are kept separate from binary
  prepared-statement parse entries.
- Repeated derived joins can reuse plans across eligible date ranges and
  connections. Prepared handles can borrow an existing shared physical plan;
  parameter bindings, selectivity samples and authorization state remain local
  to the handle. Schema, statistics, parameter-domain and session-semantic
  checks control reuse and invalidation.
- PREPARE can describe eligible direct projections over inner/cross joins
  and independent derived inputs without costing a physical join order.
  Related left-join binding paths and aggregate expression binding also avoid
  repeated work. Result aliases, origins, types and nullability are preserved.

See [prepared result metadata](optimizer-and-operators.md#prepared-result-metadata)
and [plan reuse](optimizer-and-operators.md#reusable-plans-and-the-plan-cache).

### Derived tables, grouping and correlated lookups

- Unused wildcard columns and simple aggregate outputs can be removed before
  materialization, including through eligible nested derived tables. Required
  grouping keys, filters, ordering and LIMIT boundaries remain intact.
- Join keys from a filtered driving relation can restrict a grouped producer
  before aggregation. Compatible predicates can move through eligible derived
  inner joins while preserving duplicate matches, outer-join behavior and
  conversion diagnostics. An unused optional lookup can be removed when a
  complete unique key proves that it contributes at most one row.
- An empty materialized driver can skip safe joined producers after name and
  type binding. Expressions that can emit diagnostics still execute.
- Bounded correlated index probes defer heap decoding until the candidate set
  fits the budget. Compatible equality keys can intersect before projection;
  skewed inputs retain the general execution path and scalar subqueries still
  report cardinality errors.

### Indexed extrema and filtered pages

- The bounded index extremum join now supports eligible client parameters and
  nonlocking consistent reads inside READ COMMITTED and REPEATABLE READ
  transactions. Each execution validates the parameter domains and uses the
  transaction's appropriate snapshot, including its own writes. Ties and NULL
  equality semantics are preserved.
- A grouped minimum/maximum page can use an indexed anti join to reject rows
  with a better value in the same group. A required unique lookup filter can
  run before counting page rows. Eligible aggregate threshold tests can use a
  semi join over the complete group. The final joins and page window preserve
  multiplicity and apply the offset once.
- Strict integer range probes can stop at the first snapshot-visible witness.
  The optimizer requires the actual composite probe or a bounded worst-case
  hash comparison cost, avoiding large quadratic anti-join work. Potentially
  warning-producing mixed comparisons keep their guarded or general path.

See [aggregation selection](optimizer-and-operators.md#aggregation-selection)
and [sorting and LIMIT](optimizer-and-operators.md#sorting-and-limit) for
eligibility and EXPLAIN behavior. Use a unique ORDER BY tie-breaker when
pagination must be stable.

### Access paths and execution overhead

- The optimizer compares eligible parallel heap scans with index access under
  blocking Sort/TopK operators, including worker setup, local ordering and
  final merge costs. Noncovering IN lookups account for index visits, row-ID
  deduplication and heap probes in each batch; a short IN list alone no longer
  implies cheap point access.
- Safe numeric primary-key predicates retain index access when workload
  admission parameterizes an RLS-protected query. Policy filtering and
  conversion-warning barriers remain in effect. See [row-level security](row-level-security.md).
- Eligible whole-second DATE_FORMAT comparisons on DATETIME can narrow
  B-tree and Zone Map scans. Equality includes the full fractional second,
  and the original predicate remains the final check.
- Small qualified projections reduce setup and output-buffer allocation.
  Eligible literal-contains LIKE patterns and repeated IN templates reduce
  expression and preparation work while retaining collation and NULL rules.
- Execution fallback and internal lock retries retain the original workload
  admission ticket and deadline, preventing a statement from queueing behind
  its own lease. Completion and cancellation accounting happen once.

These changes reduce planning, intermediate rows, decoding or repeated
evaluation for eligible queries. No new end-to-end performance comparison
against 1.1.4 is included here. Existing dated benchmark reports retain their
original revisions, workloads, environments and measurement scope.

## SQL and MySQL compatibility fixes

- **Result metadata.** Text and binary prepared results preserve field origins,
  nullability, declared index-part flags and automatic TIMESTAMP attributes.
  Materialized fields and aggregate expressions no longer inherit inappropriate
  input key flags. Instant column changes use logical column order when binding
  join descriptors.
- **Aggregate and temporal metadata.** COUNT reports display width 21 and the
  appropriate field attributes after grouping and materialization. DATE_FORMAT
  display widths are distinct from allocation bounds. Temporal MIN/MAX and
  merged derived fields retain their type and fractional precision with the
  appropriate result charset. With group_concat_max_len above 512, GROUP_CONCAT
  distinguishes direct LONG_BLOB expressions from materialized BLOB fields
  and accounts for charset width; its execution byte limit is unchanged.
- **Index names.** SHOW INDEX/KEYS/INDEXES and related information_schema views
  return indexed column names using their declared spelling, including after
  restart. See [metadata naming](metadata-naming.md#indexed-column-names).
- **SELECT and subqueries.** SELECT ALL preserves duplicates. Tuple IN and
  equality ANY share membership semantics for NULL, collations and exact numeric
  domains. Reusable uncorrelated membership sets respect memory budgets; if
  admission fails, the query returns an error instead of repeatedly scanning
  its producer. Volatile subqueries retain per-row evaluation.
- **Names and views.** CTEs can shadow system relations. Literal view columns
  keep their names, and views over generate_series expose queryable columns,
  including legacy qualified bodies. Derived/CTE relation resolution also
  respects sql_big_selects and max_join_size.
- **Strict conversions.** Invalid temporal expressions in writes fail
  atomically, including generated columns and INSERT SELECT. Empty/whitespace
  DECIMAL input and invalid YEAR assignments follow strict-mode errors.
  DATE assignment distinguishes numeric `127` (`2000-01-27`) from the incomplete
  character date `'127'`; complete compact strings such as `'000127'` remain
  accepted. Serial and parallel LOAD DATA apply the same character-date checks.
- **Arithmetic and warnings.** FLOAT operands of DIV promote their stored
  binary32 value to DOUBLE before decimal conversion, on either side of the
  operation. YEAR(4) declarations emit the deprecation warning without warning
  on ordinary YEAR() expressions.
- **Complexity limits.** A query block with more than 128 FROM/JOIN sources
  returns ER_TOO_MANY_TABLES before planning. See [limits](limits.md).

## Snapshot reads, recovery and operations

- **Index visibility.** Covering reads, IN lookups and index joins validate key
  ownership against snapshot-visible rows before deduplicating row IDs. Probes
  retry when rollback changes index repair state. Partition-local entries are
  checked against their own heap even when partitions reuse a row ID.
- **Strict durability.** Strict databases reject `WB_WAL_SYNC_METHOD=nosync`
  at startup and reject `SET GLOBAL wb_wal_sync_method='nosync'` without
  changing the active method. Since the setting is process-wide, a relaxed
  embedded handle cannot disable synchronization while another strict database
  is open. See [durability settings](configuration-resources.md).
- **Commit and cascade cleanup.** Admitted WAL drains and commit visibility
  records can use the bounded critical-memory reservation under ordinary
  admission pressure. Pre-decision failures remain safe to retry or roll back.
  Foreign-key cascade state is cleared during panic unwinding so a reused
  worker does not skip checks or retain stale recursion state.
- **MySQL replication controls.** STOP REPLICA/SLAVE and RESET REPLICA/SLAVE
  without FOR CHANNEL apply to every configured channel. RESET ALL also
  removes channel connection configuration. Use an explicit channel when only
  one is intended. See [STOP](statement/replication/stop-replica.md) and
  [RESET](statement/replication/reset-replica.md).
- **Backup recovery.** After explicit DISCARD_PENDING=TRUE, a source can retire
  an unpublishable local closure intent and start a replacement stream even
  when the old repository remains unavailable. The new stream needs a new
  full base; it does not recover or claim coverage of the abandoned tail.
  Normal closure still requires confirmation in the original repository.
- **Filesystem and account handling.** Unix startup and embedded storage opens
  restrict the data root to 0700, including existing roots. Server-created files
  use a process umask of at least 0077. Exact peer host accounts take precedence
  over equivalent loopback aliases. See [security deployment](security-deployment.md).

## Documentation

The English and Chinese READMEs, application examples, CLI guide and deployment
guides provide clearer entry points for reports, vector/graph retrieval,
MySQL migration and replication. The package README includes connection and
vector-distance examples. Parallel MySQL apply and relay reclamation guidance
now describe the existing implementation; these documentation changes do not
introduce a new replication protocol.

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

Package checks cover extracted file hashes, versions, TLS, typed SQL,
transaction rollback, online indexes, crash recovery and physical backup/restore.
Linux binaries also undergo ABI checks and isolated glibc 2.17 runtime checks.
ARM64 execution on the designated x86_64 Linux server uses user-mode emulation;
it does not establish native ARM hardware performance. Source regression and
package validation evidence is included in the build information file.

## Moving from 1.1.4 to 1.1.5

The [format registry](storage-format-versions.md) is unchanged from 1.1.4,
including catalog **80**, WAL **45**, collation-key semantics **7**, backup
bundle **4** and native replication protocol **5**. No new physical format
migration is introduced by this version update.

1. **Rehearse and preserve rollback.** Finish pending DDL and recovery, stop
   relevant replication channels, verify a full backup and retain the original
   binary, configuration and keys. Test the new binary on a separate copy before
   switching writers. Earlier releases still require their documented
   [upgrade checks](changing-versions.md).
2. **Check durability settings.** A strict instance configured with nosync now
   refuses to start. Select a synchronizing WAL method. Choose relaxed or memory
   durability explicitly only when its weaker guarantees are intended.
3. **Check filesystem access.** On Unix, ensure the service account owns the
   data root and can enforce 0700. Monitoring, export and backup jobs that
   relied on group traversal need access arranged through the owning account
   or a separately protected destination. Windows deployments still need ACLs.
4. **Check application SQL and metadata.** Revalidate temporal and DECIMAL
   imports, FLOAT DIV results, SELECT ALL, tuple membership, affected-row and
   warning handling, and client column descriptors. Existing window queries
   keep high precision enabled by default; assess numerical tolerance before
   opting out.
5. **Check persisted expressions.** Where generated values, functional/partial
   indexes or partition expressions depend on corrected FLOAT DIV or conversion
   behavior, compare stored results with freshly evaluated expressions on the
   rehearsal copy. Run CHECK TABLE EXTENDED. If they differ, preserve the
   original directory and use the original binary to export base columns and
   rebuild affected objects with the new binary, checking uniqueness before
   cutover. A compatible format marker does not recompute stored expressions.
6. **Review replication scripts.** Add FOR CHANNEL wherever STOP or RESET
   should affect only one channel. Verify every intended channel's state before
   resuming writes, and keep native peers on matching builds when stored
   expressions depend on corrected semantics.

For rollback after the new instance accepts writes, use a verified backup and
an independently validated logical reconciliation plan. Native replication and
physical restore do not undo SQL semantic changes. See
[changing versions](changing-versions.md).
