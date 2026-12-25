# Automatic Zone Maps

Zone Maps summarize blocks of persistent user tables so eligible scans can skip
regions that cannot match a predicate. They are enabled by default and require
no CREATE INDEX statement. The benefit depends on data layout and selectivity;
a small table, randomly mixed values, or a broad predicate can still need a full
scan. B-trees remain useful for selective point lookups and ordered access.

Zone Map predicates use the current column identity. Dropping a column and reusing its name does not transfer the old column's summary to the new column. If no usable summary exists for the live column, the scan keeps the region.

## Query normally

This disposable example verifies query behavior; its few rows do not demonstrate
a pruning speedup:

```sql
DROP TABLE IF EXISTS test.zone_map_demo;
CREATE TABLE test.zone_map_demo(id INT PRIMARY KEY, region INT, amount INT);
INSERT INTO test.zone_map_demo VALUES (1, 1, 10), (2, 2, 20), (3, 2, 30);

EXPLAIN SELECT id, amount FROM test.zone_map_demo WHERE region = 2;
SELECT id, amount FROM test.zone_map_demo WHERE region = 2 ORDER BY id;
```

The result is `(2, 20)` and `(3, 30)`. Use EXPLAIN on representative data to
inspect the chosen path; the optimizer may prefer a B-tree or ordinary scan.
Typed min/max, NULL, string-prefix, and Exact/Bloom membership summaries can
reduce the candidate pages. Every surviving row still evaluates the original
SQL predicate. Bloom membership can admit extra candidates without admitting
incorrect final rows.

## Predicate and cost boundaries

A bound must have a comparison order compatible with the stored summary.
For example, a string bound in a numeric `BETWEEN` can force floating-point
comparison, and a decimal number compared with `TIME` can use numeric order.
These cases retain the ordinary row comparison. An expression such as
`RAND(1)` varies across rows and cannot supply a single bound. A safe leading
conjunct can prune pages only when it proves FALSE before a residual.
An UNKNOWN result can still require residual evaluation. Once an expression cannot be proved safe, later
conjuncts cannot suppress its warnings or errors. Both branches of an
`OR` must be supported. INSTANT DROP removes a column from new summaries
and diagnostics. Adding the name again uses only the new physical ID.

Exact DECIMAL bounds include values wider than 128 bits. For integer and
DECIMAL columns, exact `NOT BETWEEN` bounds can exclude a zone contained
within the interval. A complete singleton bound can prove `NOT IN` false.
Integer bounds also support complete discrete coverage. For example,
`NOT IN (12,10,11)` excludes [10,12] while `NOT IN (10,12)` keeps it.
Lists over 1,024 entries skip this optimization. An unrepresentable or NULL
exclusion retains ordinary SQL evaluation. Large object columns have no
persisted bounds. A declared non-nullable large object can disprove
`IS NULL` without loading its payload.

Runtime join pruning accepts exact integer domains and small exact DECIMAL
sets. Eligible composite filters can use up to eight independent key
projections. For native integer tuples a vector hash build can retain up
to 32 rows under its memory budget. A NULL-safe projection includes NULL
when the build contains it or its absence is uncertain. A bitmap alone
provides no such evidence. The join still checks complete tuples.
Each partition is probed independently. A bare row ID has no partition
identity. A filtered batch source can split disjoint ranges within a task
under a separate memory reservation. It retains an enclosing range if
the extra tasks exceed the budget.

The optimizer prices statically selected partitions and explicit
`PARTITION(...)` lists. One estimate shares 4,096 zone observations across
the selected heaps. Sparse samples use groups of four. Dense samples use
up to 32 adjacent zones per window and stagger offsets across heaps.
More than 1,024 heaps exceed the
optional cost sample. The planner estimates evaluation and logical byte
costs over each whole heap and accounts for observed cold page misses
separately. Cached costs can track the combined mutation epochs of up to
256 resident leaves. Execution always recomputes candidates from the
current bindings and visible snapshot.

### Ordered index scans with LIMIT

When a vectorized, non-covering B-tree range scan can use a row goal
(`LIMIT` plus `OFFSET`), it can check predicate columns before decoding
the remaining output. If the index bounds prove the entire predicate, this
path skips auxiliary Zone Map discovery. Row visibility and predicate
checks still apply.

For residual filters, the executor compares the cost of building and
searching page ranges with the heap work it could avoid in the next
index window. It uses planner estimates initially and the observed row
pass rate and heap pages per candidate as the scan progresses. A bounded
sample of zones referenced by the window checks whether filtering rows
is likely to save page visits. The sample only guides the cost decision.
Only a complete probe using trusted metadata can exclude pages. If it
excludes the entire heap, the index cursor can stop immediately. This
choice does not change index order, the result limit or the choice of a
standalone Zone Map scan.

## Transactions and fallback

Serial, parallel and vectorized scans preserve MVCC visibility and
read-your-writes. A transaction's own INSERT/UPDATE must remain visible even
when an older persisted summary would exclude its new values. Snapshot reads
must likewise not lose older visible versions. The engine combines applicable
transaction changes with summaries or chooses a conservative scan.

After the setup above, this query must see the writer's updated region:

```sql
START TRANSACTION;
UPDATE test.zone_map_demo SET region = 2 WHERE id = 1;
SELECT id FROM test.zone_map_demo WHERE region = 2 ORDER BY id;
ROLLBACK;
```

The SELECT returns `1`, `2`, and `3`. After rollback, only `2` and `3` match.
Conservative summaries can retain the rolled-back value until a safe rebuild.

Missing, stale, type-incompatible, untrusted, or inadmissible optional summaries
cannot authorize pruning. AS OF queries do not treat current summaries as
historical evidence. This fallback policy does not mean incompatible storage
formats or arbitrary physical corruption are ignored; storage admission and
recovery checks still apply.

## Maintenance and controls

Writes maintain summaries and bounded changes; background maintenance repairs
eligible zones. Work is incremental and budgets scratch memory and worker
capacity. A hot zone need not block maintenance of other zones. `ANALYZE TABLE`
can explicitly rebuild summaries while refreshing statistics, subject to its
locking and resource boundaries. For a partitioned table, use
`ALTER TABLE events ANALYZE PARTITION p0` to refresh statistics and enabled
summaries on the selected leaves. Unselected leaves keep their existing
summaries. A failed or interrupted rebuild can leave partial progress.
A full refresh retains trusted bounds while publishing replacement batches
when the membership layout is unchanged. An untrusted root or a changed
layout requires a conservative reset. Background rounds revisit unfinished
heaps first after their initial complete pass. Review the storage view
before retrying.

The node switch `wb_zone_map_enabled` defaults to ON and supports GLOBAL and
persistence operations. `wb_zone_map_maintenance` controls automatic
maintenance separately. Turning off the master switch preserves stored files
and subordinate settings. Writes while it is off invalidate affected summaries.
Unchanged, trusted summaries can be used immediately after re-enabling it.
`wb_buffer_pool_quota_zone_map_pct` defaults to `0`, meaning no special category
eviction preference. Zone Map pages still use the shared buffer pool; the quota
is not a separate memory reservation or hard cap.

Use `ZONE_MAP(table)` and `NO_ZONE_MAP(table)` hints only within their documented
semantic and conflict rules. See [hints](hints.md) and the full
[maintenance configuration](configuration-resources.md#automatic-zone-maps) for ranges,
startup names, quiet/retry periods, and rebuild thresholds.

### Membership column selection

Bounds and NULL flags remain independent of optional membership filters.
After statistics collection, full rebuilds select up to 32 eligible columns
per physical heap. A leading index column, a column without a usable distinct
count, and a constant column are ineligible. The target budget per zone is
the larger of 8 KiB and one sixteenth of the zone size.

Actual equality and IN probes that reach membership tests provide feedback.
After eight such scans for a column, the next full rebuild can prefer a
frequently useful filter or replace a filter that never rejects a zone.
Missing filters get partial credit for in-range opportunities. Selection
accounts for filter bytes and favors the current layout in close decisions.
Cost samples and plain EXPLAIN do not count. Feedback ages over time as more
queries run. Each probe tracks up to eight columns and each heap tracks up to
64. Contention can drop a sample. No query values are stored.

In `information_schema.WB_ZONE_MAPS`, `MEMBERSHIP_SELECTED` describes the
target layout. `MEMBERSHIP_PROBE_SCANS` reports the decayed scan count.
Both describe a heap column and repeat across zones. `MEMBERSHIP_KIND`
describes the actual filter in one zone. After a restart, handle eviction
or schema change, selection starts from statistics again. Existing valid
filters can still be read. Writes widen or withdraw filters conservatively.

### Independent range repair

Use `REPAIR ZONE MAP` to rebuild summaries without collecting statistics.
The command runs synchronously on writable primary storage. It requires
SELECT and INSERT privileges, commits the current transaction implicitly,
and works with automatic maintenance disabled. Both the node and the
persistent user table must have Zone Maps enabled.

```text
REPAIR ZONE MAP [database.]table [PARTITION leaf | STORAGE id]
    [ZONES first TO last] [LIMIT count]
REPAIR ZONE MAP [database.]table [PARTITION leaf | STORAGE id]
    {STATUS | PAUSE | RESUME [LIMIT count] | CANCEL}
```

Specify exactly one physical leaf for partitioned tables. Find its name or
storage ID in `information_schema.WB_ZONE_MAP_STORAGE`. Zone IDs start at
zero. Both endpoints of `ZONES` are inclusive. Omitting the range selects
the current heap. A positive `LIMIT` bounds the number of zones attempted
by this invocation. For example, on a heap with at least 100 zones, run
`REPAIR ZONE MAP events ZONES 0 TO 99 LIMIT 10`, inspect
`REPAIR ZONE MAP events STATUS`, then run `REPAIR ZONE MAP events RESUME`.

Each result reports the storage ID, state, first zone, exclusive end,
next zone, replacements and deferred zones. The next zone advances only
after a batch publishes. A concurrent writer or older snapshot can require
a conservative union or a deferred replacement. A finished pass with any
deferred zones reports `PARTIAL`. Retry the affected range after the
conflict clears. A trusted root retains summaries outside the range.
Repairing an untrusted root first establishes an Unknown baseline.
Omitted zones then stay eligible for an ordinary scan.

Another connection can request PAUSE or CANCEL. A request takes effect at a
batch boundary. Batches cover at most 64 zones and 64 MiB of nominal heap
space. CANCEL retains published batches. RESUME requires a paused job on
the same handle and generation. Progress is local to the handle. After a
restart, eviction, table replacement or full rebuild, check the current
storage ID and zone extent and start a fresh range. The logical binary log
omits all forms of `REPAIR ZONE MAP` because zone IDs and cursors depend
on the local heap. Published summaries use the existing WAL, recovery
and native replication paths.

### Preview and batch repair

The optional [Python helper](../scripts/zone_map_repair.py) needs PyMySQL.
It prompts for a password or reads `WB_ZONE_REPAIR_PASSWORD`. Use exact
schema and table names. For a local server on port 4837, run

```sh
python3 scripts/zone_map_repair.py test events --user operator --max-zones 64
python3 scripts/zone_map_repair.py test events --user operator --storage 123 --first 10 --max-zones 32 --batch 4 --zones-per-second 8 --apply
```

The default preview reads only metadata visible to the caller. It interleaves
leaves, counts visible reasons per column and reports nominal heap pages
for the inspected targets. Use `--first` to advance each leaf's starting
zone and repeat `--storage` to select leaves. Page estimates exclude undo,
concurrent changes and repeated reads. Restricted visibility may hide work.

`--apply` prioritizes leaves with the most targets in the sample and starts
fresh contiguous ranges for missing, unknown, untrusted or withdrawn
summaries. It skips busy leaves and paces batch starts. Each command still
uses the server's privilege, snapshot, cancellation and memory checks.
Inspect partial repairs before starting another run. The helper does not
resume old cursors or truncate files.

## Verify and diagnose

```sql
SELECT @@GLOBAL.wb_zone_map_enabled;
SELECT * FROM information_schema.WB_ZONE_MAP_STORAGE;
SELECT * FROM information_schema.WB_ZONE_MAPS;
SELECT METRIC_NAME, METRIC_VALUE FROM information_schema.WB_ENGINE_STATUS
WHERE METRIC_NAME LIKE 'zone_map_%';
```

`PENDING` can indicate incomplete coverage or stale changes below the repair
threshold. Check the individual column states as well. An unordered
`LIMIT` on a direct, unfiltered `WB_ZONE_MAPS` batch scan can stop metadata
production after the requested rows and offset. A filter, sort, join,
aggregate or DISTINCT must see its required input before that limit applies.
Inspect `WB_ZONE_MAP_STORAGE.LAST_ERROR` and the maintenance settings before
assuming a table has useful pruning. Metadata queries are diagnostic snapshots,
not catch-up barriers.

Compare identical ordered results with and without eligible pruning, then
compare EXPLAIN ANALYZE and counter deltas under equivalent cache conditions.
TREE plans show the columns used for pruning, inspected zones, storage count
and exact or sampled estimates. EXPLAIN ANALYZE attributes candidate time,
scheduled pages, skipped pages, tasks and fallbacks to the scan operator.
An empty candidate set is successful pruning. TREE and JSON runtime plans
include nonzero diagnostic counters where available.

| Counters | Unit and interpretation |
| --- | --- |
| `zone_bounds_rejects`, `zone_null_rejects`, `zone_member_rejects` | Predicate leaves rejected for a zone by the range, NULL flags, or membership test. Several branches of an OR may inspect one zone, so these counts cannot be summed to get skipped zones. |
| `zone_unknown_zones`, `zone_snapshot_zones` | Zones retained because zone metadata is missing or unusable, or because a rebuild is newer than the read horizon. |
| `zone_memory_fallbacks`, `zone_untrusted_fallbacks`, `zone_unsupported_fallbacks`, `zone_read_fallbacks` | Heap probes that fell back due to a budget refusal, loss of trust, unsupported predicate or read mode, or metadata access error. |

The `COVERAGE_REASON` column of `WB_ZONE_MAPS` distinguishes missing
or unknown evidence, unsupported types or order, snapshot waits, truncated
prefixes, saturation and missing targeted membership. A membership limitation
can coexist with usable bounds. Aggregate by storage ID and column within
the inspected scope.

`WB_ZONE_MAP_STORAGE` exposes `HEAP_PAGES`, `ZONE_PAGES`, a separate
`REPAIR_STATE`, `REPAIR_STOP_REASON`, first, exclusive end and next zone,
replacements, attempts and deferrals. A paused cursor can coexist with an idle builder.
`MAINTENANCE_NEXT_ZONE` and `MAINTENANCE_RETRY_UNIX_MS` describe background
work. `LAST_ERROR` reports an active failure. `ERROR_HISTORY` retains the
most recent failure for the lifetime of the handle. Its time is given by
`LAST_ERROR_UNIX_MS` (zero before the first failure). Record cache bytes
include backing allocations retained after removal. Cache hits, misses
and evictions are local to the handle.

When a background retry fully checks the failed window and finds no work,
it clears the active maintenance error and retry deadline. The builder returns
to `IDLE` without publishing a new generation or incrementing the rebuild count.
The storage state still reflects coverage and independent errors. A busy
maintenance lock, cancellation or a deferred hot zone does not count as a
successful check. The previous error and its timestamp remain in
`ERROR_HISTORY` and `LAST_ERROR_UNIX_MS`.

The engine status counters remain process-wide. Legacy membership check
and rejection counters include planning. Use `zone_map_plan_membership_checks`,
`zone_map_execution_membership_checks` and the corresponding `_rejections`
counters to separate them. `zone_map_aux_membership_checks` and
`zone_map_aux_membership_rejections` cover auxiliary range probes. `zone_map_dynamic_candidate_pages` counts pages
proposed before task intersection. `zone_map_dynamic_input_pages`,
`zone_map_dynamic_output_pages` and `zone_map_dynamic_output_tasks` describe
each vector filtering step before dispatch. Multiple filters can process
the same task. In vector scan plans, `zone_dispatched_pages` counts pages
handed to bounded scan calls, which can differ from candidates after LIMIT.
These counts do not measure physical reads.
`zone_map_maintenance_lag_ms` samples the age of the last observed mutation
on a heap selected for maintenance. A zero value can also mean its
in-memory handle has no recorded mutation time. Use an isolated workload
for before/after deltas.
`TRUSTED_LSN` is NULL because the mutable tree has no single durable watermark.
`zone_map_zones_skipped` and `zone_map_scan_pages_skipped` have different units.
Buffer-pool read counters measure database page reads, which can hit the OS
cache; they are not physical disk I/O counts or a direct measure of wall time.

Zone Map `.zm` files use shared 16 KiB pages and participate in WAL, checkpoints,
backups and native replication. Do not remove them manually. See
[storage and recovery](storage-format.md), [optimizer access paths](optimizer-and-operators.md),
and [resource diagnostics](configuration-resources.md#zone-map-maintenance-and-diagnostics-supplement).
