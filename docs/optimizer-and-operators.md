# Optimizer and Query Execution

This guide explains access paths, joins, execution modes, and how to diagnose
query plans. Use [Hints](hints.md) for hint syntax and
[Configuration](configuration.md) for optimizer and execution settings.

## Planning and Statistics

wodenbase selects physical plans from the SQL, schema, available indexes, statistics,
session semantics, optimizer settings, and valid hints. Plans specify access
paths, join order and algorithms, and parallel topology. Runtime memory pressure
can change batches, prefetching, and spill behavior within an operator.

Statistics include row counts, distinct counts, NULL fractions, value
frequencies, and histograms. Missing statistics use conservative estimates.
After substantial DML, EXPLAIN can mark statistics as stale. Run
[`ANALYZE TABLE`](statement/admin/analyze-table.md) and compare estimated with
actual rows before changing hints or cost settings.

Estimates describe expected output, while access-row estimates describe the
rows scanned or probed. A scan can read a million rows and return only one
hundred. Join fanout, skew, stale statistics, and missing correlation information
can make estimates differ from observations.

When statistics are missing for a materialized derived table, the optimizer
can use a projected primary key, unique key, or complete grouping key to
estimate equality join fanout. Matching just part of a composite key does
not establish uniqueness. These estimates affect plan costs only. The
executor still checks each match and preserves duplicates.

Costs rank alternative plans; they are not elapsed milliseconds. JSON EXPLAIN
exposes cost, memory, and spill estimates for diagnosis. Inspect cost settings
with `SHOW VARIABLES LIKE 'cbo_%'`; global changes can invalidate cached plans
and should be evaluated against representative application queries.

The [RRF fusion operator](hybrid-search.md) plans each ordered branch
independently under one statement snapshot and memory budget. EXPLAIN shows
the planned branch access paths. ANALYZE reports branch status, candidate
counts, overlap, timing, and reserved memory. A proven outer window caps the
estimated fusion output at `LIMIT + OFFSET`. The map still accounts for all
active input lists. Branch limits and relational filters, joins, aggregation,
and windows retain their original semantics.

## Scan and Access Path Optimization

### Candidate Generation

Partition pruning removes irrelevant partitions before access paths are compared.
Ordinary B-tree candidates include:

- Unique or non-unique equality `IndexLookup`;
- `IndexMultiLookup` for IN-lists;
- `IndexRangeScan` on a single column or a composite prefix;
- `IndexFastScan` covering the query;
- Index scans with no predicate that still provide ORDER BY/GROUP BY order;
- `IndexInLookup` driven by a subquery result;
- Sequential heap scans and Zone Map page-range scans.

Candidates are compared not merely on "whether an index exists" but on how
many leaf/heap pages must be read, whether the index covers the query, output
width, index-to-heap correlation, whether an upper-level Sort/Hash Aggregate is
eliminated, LIMIT row goals, and hints. A low-selectivity index may lose to a
sequential scan; an ordered or covering index that eliminates expensive
upper-level operators may also win the complete plan even when its local scan
cost is higher.

### Scan Operators

| Operator | Data source and use | Key semantics |
| --- | --- | --- |
| `ValuesScan` | `VALUES` or constant relations with no FROM | Expressions are evaluated lazily per row; supports parameters, warnings, and cancellation |
| `JsonTableScan` | `JSON_TABLE` | Expands JSON after the operator opens; column definitions belong to the plan |
| `SystemScan` | information/performance/mysql/sys relations | Catalog rows participate in joins/aggregation/sorting through the ordinary physical pipeline |
| `CteScan` | Materialized CTE/derived results | Supports filter and column pruning; reuses the CTE registry |
| `GenerateSeries` | Integer, fixed-point numeric, and timestamp series | Can carry ordinality and a residual filter |
| `SeqScan` | Sequential heap scan | Baseline for MVCC, predicates, runtime filters, partition and column pruning |
| `RowIdLookup` / `RowIdBatchLookup` | Direct SQL ROWID heap access | Decodes the table-local partition tag and page/slot, preserves MVCC and residual predicates, and requires no B-tree probe; see [SQL ROWID](rowid.md) |
| `ZoneMapScan` | Zone Map candidate pages + heap scan | The Zone Map prunes pages only; the original predicate must be rechecked row by row; falls back safely when metadata is unavailable |
| `IndexLookup` | Single-key point lookup | `exact` distinguishes exact semantics; can be covering or fetch back to the heap |
| `IndexMultiLookup` | Multi-key/IN point lookups | Deduplication, ordering, and residual semantics are kept correct by the executor |
| `IndexMerge` | RowId union/sort-union/intersection across multiple B-trees of the same table | After merged deduplication, performs unified MRR heap fetches and rechecks the full predicate; supports partitioning, DML, and spill |
| `IndexRangeScan` | Bounded/unbounded B-tree ranges | Can run forward or backward; reads leaves directly when covering, otherwise windowed MRR heap fetches |
| `IndexFastScan` | Full or range scans over covering indexes | Reads only B-tree leaves and never touches heap payloads |
| `IndexInLookup` | Index driven by `column IN (subquery)` | The subquery first forms a key set, then prefix+IN probes run |
| `FulltextScan` | FULLTEXT postings and BM25 | MATCH postings produce candidates while the ordinary residual still rechecks; can be combined with B-tree/Zone Map candidate intersection |
| `SpatialScan` | MBR candidates from persistent R-tree pages | The R-tree returns a superset; exact spatial predicates must be rechecked |
| `VectorIndexScan` | HNSW/IVF vector KNN | After candidates are generated, re-ranks using MVCC-visible heap vectors; the approximate index affects recall but never relaxes visibility |
| `VectorBruteScan` | Exact brute-force KNN | Scans all visible vectors with a bounded Top-K; materializes only the winners |

A short `IN` list can still match many rows per key. For noncovering
`IndexMultiLookup` with estimated fanout, the optimizer prices index leaf
visits, row ID deduplication and heap probes within each read batch. A
page visited by two batches counts twice toward lookup work, even if it
stays in memory. Covering and exact unique lookups keep point-probe costs.

On selective scans with wide output, the executor can evaluate leading
simple conditions in an AND expression before decoding the remaining
columns. Only a definite false result rejects a row at this stage. The
full filter still runs for surviving rows, including those with an unknown
result, so later expressions retain their SQL warning and NULL behavior.

Covering access still respects heap MVCC visibility. A partition's local
index order is not automatically a global order; cross-partition results can
require a Sort.

### Partial Index Eligibility

A [partial index](partial-indexes.md) is an access candidate only when the query
implies its `WHERE` predicate under the index's captured expression semantics.
Proofs cover supported matching/conjunction/disjunction, range, IN and non-NULL
forms; other shapes retain a complete access path. This applies to B-tree and
special indexes, including filtered vector retrieval. FORCE INDEX cannot make
an inapplicable index complete. Parameter-dependent eligibility is checked with
the current execution's bindings rather than reused from a prior value.

See [automatic Zone Maps](zone-maps.md) for pruning and transaction visibility.

### Safety Boundaries of Special Access Paths

- Zone Maps, spatial indexes, full-text pre-filtering, and runtime Bloom
  filters are candidate filters, not final semantic decisions.
- HNSW/IVF are approximate candidate generators; the executor reads
  currently visible native heap values and recomputes distances. Explicit
  SQ8/SQ4/PQ/BQ payloads affect candidate scores, while `quantization=none`
  retains native scores. Search breadth and candidate retention can still
  limit recall after exact re-ranking. Unusable coverage and pending PQ
  training fall back to exact scanning; JOIN, aggregation, DISTINCT, and
  window queries retain their complete relational input. See
  [vector query tuning and diagnostics](vector-indexes.md).
- Temporal `FOR SYSTEM_TIME AS OF` uses a historical snapshot; when historical
  indexes are degraded it falls back to heap/undo, and it must never return
  the current version in place of a historical one.
- A covering index requires that every column still needed by the projection,
  the predicate, and upper levels be provided by valid key/INCLUDE columns; a
  prefix index must not impersonate coverage of full values.
- Hints such as `FULL_SCAN`, `INDEX_FFS`, and `USE_INDEX` influence candidates
  only when semantically feasible; see [`hints.md`](hints.md) for the detailed
  conflict and warning rules.

## Join Optimization

The optimizer compares legal join orders and algorithms using cardinality,
available indexes, ordering, memory, and hints. Outer joins, SEMI/ANTI joins,
and correlated Apply operators constrain reordering to preserve SQL semantics.

For a left join followed by an independent inner join, the optimizer can
compare the written order with a plan that filters the preserved input
first. For `*` and `alias.*`, the optimizer considers this alternative
when predicates are safe to reorder and the inner join is expected to
eliminate most rows from a large input. Wildcard columns follow the original
SQL scope and column order, including when the physical join order changes.

A correlated `EXISTS` or `NOT EXISTS` can become a semi or anti join even
when an inner table reuses an outer alias. For eligible equality predicates
the optimizer resolves references in their original scopes and assigns
private aliases to conflicting inputs. The optimizer keeps the subquery boundary when it
cannot prove the binding or when moving the predicate could change
warnings, errors, or volatile evaluation. Use `EXPLAIN ANALYZE` to distinguish a join from `Apply`.

An integer comparison on `DATEDIFF` between a DATE or DATETIME column
and a statement clock such as `NOW()` or `CURDATE()` can reduce a join
input early. The optimizer first checks which inputs can be filtered
without changing outer join semantics. The clock is bound on execution
and respects the session time zone. The original condition remains above
the join. Zero and calendar-invalid dates pass the early check so that
diagnostics are produced at the original evaluation point. Real-time
functions such as `SYSDATE()` are ineligible.

### Join Algorithm Selection

| Operator | Applicable shape | Execution characteristics |
| --- | --- | --- |
| `NestedLoopJoin` | Arbitrary conditions, small inputs, no usable equality hash/index path | Materializes or caches the inner side and evaluates the condition pair by pair; cost grows with the product of both sides |
| `IndexNestedLoopJoin` | The right side's join key matches an index prefix | Outer keys drive point/range probes; supports covering access, column pruning, and batched probes |
| `HashJoin` | One or more equality/NULL-safe keys can be extracted | Chooses a build side, hashes the keys, then probes; the non-equality part remains a residual |
| `AdaptiveJoin` | Estimates are uncertain and multiple algorithms are legal | The plan explicitly retains Hash/INLJ/NLJ candidates and a preference, and switches safely inside the node based on measured build/outer sizes |

The Hash Join build side is chosen by weighing the join type, row counts and
widths of both sides, input costs, output preservation rules, and spill risk.
SEMI/ANTI without a residual can use a key-only set that carries no right-side
payload. At runtime, a Bloom filter, an exact integer set, or a key set can be
injected into the probe scan; the parent join always remains the final
correctness check.

When a selective input can probe a complete unique B-tree key on a
direct join, the optimizer can skip generating a redundant single-column
`IN` subquery. Other join edges remain eligible for filter propagation.
The optimizer still costs the available join algorithms and retains the
original join conditions.

A small, deterministic query projecting one table's columns with
`alias.*` can finish on the current worker when the expanded columns fit
the query budget. The executor checks column ownership and limits the
probe to 256 rows. If the estimate is too low, it discards the provisional
rows and diagnostics and streams the query using the same read view.

For repeated batches of exact unique-index probes, an index can retain
up to four sorted runs of positive key-to-row-ID mappings within a
256 KiB budget charged to the derived cache. Reuse requires matching
keys and an unchanged index generation with no active writer. The
executor still reads the visible heap version and evaluates residual
predicates. Older snapshots, pending index repairs and transactions
with their own changes use the ordinary visibility checks.

When memory is insufficient, Hash Join uses Grace partition spill. A hot
partition that remains too large can be recursively repartitioned, protected by
bounded depth, grants, and quotas; when it cannot continue safely, an explicit
error is returned. AdaptiveJoin's algorithm switch is part of that physical
node's definition; the executor is not allowed to re-plan arbitrary ordinary
join nodes on its own.

## Aggregation, DISTINCT, Sorting, and Windows

### Aggregation Selection

An ordinary GROUP BY compares Hash Aggregate against Sort + Streaming
Aggregate; if the input is already ordered by the group key, Streaming can be
chosen directly. Per-group state size is estimated from the actual aggregate
functions; `COUNT(*)`, `GROUP_CONCAT`, and DISTINCT aggregates cannot share a
single fixed width.

| Operator | Applicable condition | Memory and ordering |
| --- | --- | --- |
| `HashAggregate` | General GROUP BY/unordered input | Builds state keyed by group key; supports partition spill |
| `StreamingAggregate` | Input is contiguous by group key | Keeps only the current group, approximately O(state of a single group) |
| `HashRollupAggregate` / `StreamingRollupAggregate` | `WITH ROLLUP` | Use hash or prefix-ordered accumulation, respectively |
| `HashGroupingSetsAggregate` / `StreamingGroupingSetsAggregate` | Grouping sets | Prefix chains can stream; otherwise the hash path is used |
| `IndexAggregate` | Narrow single-table shapes of COUNT/MIN/MAX/COUNT DISTINCT | Consumes index boundaries or leaves directly without producing ordinary input rows |
| `CoveringIndexAggregate` | All columns needed by the group/aggregate are covered by the index | Scans leaves and updates state directly; can be bounded to a range |
| `ParallelHashAggregate` | Large, parallelizable hash aggregation | Partitions by group hash, guaranteeing each group belongs to exactly one worker |
| `ParallelIndexAggregate` | Splittable covering-index aggregation | Workers process leaf slices; the coordinator merges partial state |

Row-based and vectorized aggregation preserve the same overflow, scale, NULL,
and grouping semantics. Streaming aggregation requires a compatible key order.
For ordered prefix grouping sets, the executor closes each affected group
at the first changed key. Duplicate grouping sets retain separate states.
Empty grouping sets produce a row even for an empty input. The finest
preaggregation stage respects the physical parallel degree, including
serial plans.

For ROLLUP and grouping sets, JSON plans report the grouping strategy,
the worker limit and whether the grouping stage is blocking. A worker
limit is an upper bound. It does not measure actual parallel activity.
TREE and JSON plans identify the index aggregate access method with
`aggregate_access` set to `boundary` or `covering`. Mixed covering aggregates can deduplicate
a complete CHAR or VARCHAR key for `COUNT(DISTINCT column)` with the
column's collation. Prefix indexes and unsupported expressions retain
the general path.

DISTINCT uses `StreamingDistinct` when the input is already sorted by the
projection keys; otherwise `Projection { distinct: true }` uses spillable
hash-deduplication semantics.

For a simple derived table, `SELECT COUNT(x) FROM (SELECT DISTINCT v AS x
FROM t) d` can use `COUNT(DISTINCT v)` directly. Both forms ignore NULL.
The rewrite requires a single projected column and preserves the inner
filter. Computed keys, multiple keys, grouping, and inner pagination keep
their query boundary. A scalar `COUNT(*)` can consume distinct rows directly,
including the NULL representative, without restoring their original order
after a spill. Consumers that depend on order retain the stable path.

A derived table that projects a single wildcard over inner or cross joins
can discard unused output columns before materialization. The optimizer
binds the wildcard against the original inputs and retains columns needed
by the consumer, including join conditions, residual filters and ordering.
It can move a leading sequence of compatible local predicates into the
join block while leaving a grouped input's aggregation domain intact.
The first predicate that cannot move, such as a string-to-number comparison,
and all subsequent predicates stay outside this join. This preserves
short-circuit evaluation and the number of conversion warnings.
This optimization requires no row bound. A filter on an optional input
can still prevent early termination even when column pruning succeeds.

For a grouped derived table over a single input, the optimizer can trim
unused fields and simple aggregates before materialization. It binds wildcard
columns and checks grouping rules first. For a wildcard over another
single-table wildcard, pruning can reach the base scan even when the inner
query has a removable `ORDER BY`. Group keys remain available when the
outer query does not return them. An inner `LIMIT` or `OFFSET` preserves
the row selection boundary.

A join on a grouping column can also restrict the input to keys from a
filtered relation on the driving side. This membership test preserves
duplicate rows within each group and keeps the original join and filter.
The optimizer can follow a required equality through an earlier inner
join when the comparison domains agree.
An optional join alone does not establish such an equality.

The key filter uses the ordinary subquery access paths and can use an
existing index. Look for `Using IN subquery lookup` in `EXPLAIN` when
the planner chooses indexed probes. A limit, grouping sets, window
expressions, or a comparison requiring a different collation can prevent
the rewrite. Permissive grouping still provides no guarantee about which
row supplies a nonaggregated column.

In a consistent read, a projection joining grouped derived tables can
also omit unused base tables on the right of a `LEFT JOIN`. Each omitted
lookup must match at most one row. Ordinary equality must cover a complete
unique key with matching comparison domains, including string collation.
The optimizer checks dependencies from the last join back to the first.
A column used by a filter or a retained join still requires its source.
Partial keys, null-safe equality and additional non-equality conditions
keep the lookup.

A consistent read at READ COMMITTED or REPEATABLE READ can fuse a join
to a derived `MIN` or `MAX` over the same table when both inputs have
the same equality-constrained index prefix. The join must match every group key and the signed integer
extremum. The operator keeps all ties and excludes NULL equality keys.
It can also evaluate a second scalar extremum over the first set of ties
and probe a unique right-hand table for an optional left join. A unique
two-column index can supply a single visible endpoint directly.

Client prepared statements can bind a VARCHAR prefix or a signed integer
prefix or bound. The executor checks types, character repertoire and
agreement between repeated predicates on each execution. NULL bindings
and comparisons requiring implicit conversion use the general plan.

Within a transaction, the operator uses the statement snapshot at READ
COMMITTED and the pinned snapshot at REPEATABLE READ. It retains visibility
of the transaction's own writes. Locking reads, unsupported
expressions, oversized candidate sets and insufficient working memory
use the general derived-table plan. A session can reuse column descriptors
across reads of the same schema and projection. Within one read-only
snapshot a session can also reuse the location of a unique endpoint for the same
key and direction. The executor reads the visible row again, verifies
the key, and repeats the index lookup if validation fails. No row
payload is cached. Static EXPLAIN describes the general plan. TREE and JSON
EXPLAIN ANALYZE report `Bounded index extremum join` when fusion succeeds.

### Sorting and LIMIT

| Operator | Selection condition | Complexity/characteristics |
| --- | --- | --- |
| `Sort` | A complete global sort is required | Precomputes fallible sort keys; in-memory runs or external merge |
| `IncrementalSort` | The input already satisfies a non-empty ORDER BY prefix | Sorts only the remaining suffix within each equal-prefix group |
| `TopK` | `ORDER BY ... LIMIT` with a small enough `offset + limit` | Bounded heap, O(k) memory, followed by ordered output |
| `TopWindow` | Better than maintaining a huge TopK for deep pagination | Quickselect/windowed selection; outputs only the requested page |
| `Limit` | Ordinary LIMIT/OFFSET | Stops early on streaming input; a parameterized limit is rebound at execution time |
| `ParallelSort` | Large sorts that can run in parallel | Workers sort locally; the coordinator performs a k-way merge |
| `ParallelTopK` | Small k over parallel input | O(k) per worker; at most `degree × k` rows are merged at the end |

For a bounded `ORDER BY` on columns of the preserved table, the optimizer
can compare the ordinary join plan with a plan that places `TopK` below
a chain of `LEFT JOIN` lookups. Each lookup must use ordinary equality in
matching comparison domains and cover a complete unique key. The driver
must apply all filters before ranking. A filter above the joins, ordering
by a right-side column, or a lookup that can multiply rows prevents this
pushdown. The inner heap retains up to `offset + limit` rows. The final
`Limit` applies the offset once, above the joins.

For a small page from a wide, nonpartitioned heap, a vectorized `TopK`
can scan just the filter and ordering columns along with row addresses.
It fetches the projected columns of the winning rows in order using the
same statement snapshot. This also works without a primary key.
`EXPLAIN ANALYZE` reports the number of rows fetched this way as
`deferred_sort_rows` on the `TopK` node. Dirty reads, sampling, historical
table references and runtime filters use the ordinary scan path.

For a small unordered page over a materialized derived table followed by
`LEFT JOIN`s, the optimizer can push a filter on the preserved side into
the derived table, trim unused columns and cap its output at `offset + limit`.
Each qualifying driver row produces at least one result. The final limit
and offset stay above the joins to handle multiple matches. An unused
right input can be removed when ordinary equality covers a complete
unique key or a full set of grouping columns with compatible comparison
semantics. Later join conditions count as uses. Ordering, distinct output,
window functions and locking reads prevent this rewrite. Without `ORDER BY`,
the selected rows can vary across plans.

A filter on a nullable lookup normally prevents early pagination. One
exception is an indexed self-join that selects the rows holding a group
minimum or maximum. For one grouping column and an integer extremum, a
B-tree starting with those two columns can support an anti join against
the unfiltered table. The candidate must have non-NULL keys and no strictly
better row in its group. Ties survive. A null-rejecting filter on one
unique lookup can be checked inside the driver before counting rows.
The outer lookup, predicate and page window remain in place. A grouping
name that conflicts with a different output alias keeps the grouped read
so that the server can report the ambiguity.

The optimizer checks the chosen index for both the group key and the
extremum. For a non-covering index probe with a single strict integer
comparison, the executor walks the range in the statement snapshot and
stops at the first visible match. A hash anti join can compare every pair
when all versions share a group. The optimizer only accepts this alternative
when the square of the estimated table size fits within one batch of
candidate pairs. For a large witness build, it can instead price an
indexed range probe against the requested prefix. The probe must pass
the same index checks and reduce estimated cost. Otherwise the grouped
plan remains in place.

A comparison of a string column with an integer can produce conversion
warnings. One snapshot check covers repeated `=` and `<>` comparisons on
the same column. Unsafe values retain the grouped plan. Plain `EXPLAIN`
does not scan data and shows the conservative plan. Use `EXPLAIN ANALYZE`
to see the selected operators and client timing to include the column check.
For a projected text field with a known origin, a complete frequency table
can inform the estimate by counting distinct spellings with equal numeric
values. Estimates never authorize conversion or row elimination.

An additional grouped lookup used only to test `MAX(x) > c` or
`MIN(x) < c` can become a semi join before pagination. Inclusive comparisons
are eligible too. The lookup must preserve the complete group, use an
indexed grouping key and compare an integer measure with an integer
constant. An earlier row can satisfy the test even when the extremal row
does not. Other dependencies on the aggregate retain the original join.

An empty, resident driver can skip a joined derived input after binding
when all outer joins preserve emptiness and the skipped block contains
only safe projections, comparisons and supported grouped inputs. The
same guard applies to dependent producers in `EXPLAIN ANALYZE`. Expressions
that could emit diagnostics still run.

For a `DATETIME` formatted with `DATE_FORMAT(ts, '%Y-%m-%d %H:%i:%s')`,
a comparison with a typed whole-second constant can restrict B-tree
and Zone Map scans to the corresponding time range. Equality includes
the entire fractional second. The original predicate remains in place
and special temporal values retain their diagnostic path.

If a B-tree, a KNN scan, or an existing Sort already provides the full
required order, the planner eliminates the redundant Sort. When only a partial
prefix is provided, IncrementalSort can be used. Sort expressions are
evaluated once per row and the keys are saved; comparators must not re-execute
expressions that could error, produce warnings, or call stored functions.

For wide input, the batch sort can retain immutable column buffers and order
compact row positions alongside the evaluated keys and stable ordinal.
The operator gathers payloads when emitting a page or writing a spill block.
It can trim unused buffer capacity before retaining a batch. If an input
batch exceeds the run limit but its keys and row positions fit, the operator
can write it as one run before requesting the next batch. The query budget
still covers the input. The sort run peak excludes transient producer
buffers. Sparse selections, oversized keys, row-ordered evaluation, payload
tie breakers and bounded heaps can use ordinary row admission. For a full sort,
`EXPLAIN ANALYZE` reports rows admitted by reference as `deferred_sort_rows`,
including rows subsequently written to runs. It does not count saved bytes.

The optimizer estimates resident state separately from bytes written over
merge passes. For sorts, `est_spill` estimates cumulative logical writes
before compression. Actual `spill_bytes` depend on encoding and compression.
The optimizer uses the planning memory baseline, configured run and fan-in
limits, and available key widths. For incremental sorts it can use joint
prefix cardinality or single-column frequencies including NULL. A missing
prefix estimate falls back to full-sort costing. A large prefix group may
spill independently. TopK prices retained candidates and TopWindow prices
key storage and payload spooling. These estimates are approximate. Live
memory grants, file limits and actual input widths determine runtime spill.

### Projection, Filter, and Window

| Operator | Purpose |
| --- | --- |
| `Projection` | Computes SELECT columns, aliases, and optional hash DISTINCT |
| `Filter` | Applies genuine post-scan/post-join WHERE/HAVING filtering to the input result |
| `Apply` | Executes correlated subquery predicates that could not be decorrelated, with batched reuse by correlation key |
| `WindowAgg` | Groups window specifications by shared `(PARTITION BY, ORDER BY)`, reusing a single sort |

`ROW_NUMBER`, `RANK`, and `DENSE_RANK` can carry per-partition Top-N
information when a provable upper-bound predicate holds, retaining only the
necessary prefix. Window frame, peer, NULL, and ordering semantics are still
validated by the full window implementation.

## Set Operations, CTEs, and Materialization Boundaries

| Operator | Behavior |
| --- | --- |
| `SetOp` | `UNION ALL` can concatenate streams; UNION DISTINCT, INTERSECT, and EXCEPT use spillable hash-count/deduplication state |
| `Materialize` | An explicit, reusable, spillable pipeline boundary for multiple scans of a CTE/derived relation |
| `RecursiveUnion` | The anchor runs once; the recursive part iterates over the previous round's delta until the delta is empty or the maximum depth is reached |
| `CteScan` | Reads materialized results from the active registry; supports filter and column pruning |

The strategy for non-recursive CTEs weighs reference count, body cost, and
volatility: a single reference is usually inlined; recursive CTEs and CTEs
containing volatile functions must be materialized; with multiple references,
the cost of one materialization plus multiple scans is compared against
inlining each reference. A recursive `UNION DISTINCT` CTE must additionally
deduplicate against historical results.

EXPLAIN represents materialization explicitly, with its associated costs,
memory use, and spill behavior.

## Parallel Plans and Exchange

Parallel nodes are never exposed bare in the tree; parallel scan nodes are
usually collected by an `Exchange`:

| Operator | Parallel partitioning |
| --- | --- |
| `ParallelSeqScan` | Disjoint heap page ranges/morsels |
| `ParallelZoneMapScan` | The coordinator generates candidate ranges; workers dynamically claim morsels |
| `ParallelIndexFastScan` | Disjoint B-tree leaf slices; output is unordered |
| `ParallelIndexRangeScan` | Leaf slices + in-worker heap fetches; output is unordered |
| `ParallelIndexAggregate` | Partial aggregates over leaf slices |
| `ParallelHashAggregate` | Hash partitioning by group key |
| `ParallelRollupAggregate` / `ParallelGroupingSetsAggregate` | Executed per partition, then merged per the corresponding aggregation semantics |
| `ParallelSort` / `ParallelTopK` | Local sort or local Top-K over input chunks |
| `Exchange` | Unordered concatenation, reuse of an exact global sort order, or an explicit sort and merge with spill support |

Automatic parallelism considers input size, page count, and the expected
benefit after worker setup costs. For a simple single-table query where a
blocking `Sort` or `TopK` will establish the requested order, the optimizer
can compare a parallel heap scan with index access before choosing a path.
The sort cost includes the selected input once, worker-local ordering and
the final merge. An index that supplies the order can still stop early.
`PARALLEL(n)` can request a degree and `NO_PARALLEL` forbids the rewrite;
order-sensitive ancestors such as natural index order, streaming aggregation,
and ordered LIMIT block parallel scans that would destroy the order. At
execution time, only morsels and batches can be adjusted within the
established topology; an Exchange must not be added or removed because of the
current load.

During vectorized parallel hash aggregation, finalizers claim whole
partitions in descending order of estimated work. Weights include live
partial states and estimated expansion of spilled data. The replay degree
accounts for the largest partitions that could run simultaneously.
The parallel ROLLUP merge balances owned partitions across workers and
restores partition order before deriving subtotals. These choices preserve
the merge order of partials within a group. They do not split a single group.
`EXPLAIN ANALYZE` reports `finalize_workers` and `weighted_partitions` on
these paths. The latter counts partitions with a positive scheduling
estimate and can differ from the number of partitions written to disk.

## Prepared Result Metadata

For a direct column projection over a base table and inner or cross joins
with independent derived inputs, PREPARE can bind result metadata without
choosing a physical join order. It validates column references and static
collations, describes each input and preserves aliases, catalog origins,
wire types and flags. Wide projections share a column lookup for the
duration of that binding. Preparing the statement again resolves the
current schema. Outer joins, LATERAL references and merged USING or
NATURAL columns continue to use their existing binding paths.

## Reusable Plans and the Plan Cache

A cached plan retains the normalized query, physical operators, object
dependencies, and reusable expressions. The cache key
includes the typed/auto-parameterized SQL fingerprint, the current database,
and the session semantics that affect semantics and plans. The following
changes invalidate a cache entry or prevent a hit:

- DDL, catalog/schema version, or dependent-object changes;
- CBO epoch, statistics, or related engine epoch changes;
- Semantic changes in key components such as `sql_mode`, time zone,
  character set/collation, and `optimizer_switch`;
- An incompatible plan signature of prepared parameters or LIMIT magnitude
  bucket.

A simple derived input on the right of a left equijoin can have a
separate producer plan and consumer plan. Execution materializes the
current input each time. Reuse of a consumer containing a transparent
CTE scan requires matching column descriptors and cardinality.

Parameters are still bound lazily at execution time. Parameters inside index
keys, LIMIT/OFFSET, and vector query expressions are re-resolved in the
current execution context; values from the first execution must never be
permanently baked into result semantics.

## Execution Modes and Resource Limits

### From Plan to Execution

| Execution mode | Typical use | Fallback behavior |
| --- | --- | --- |
| Compiled fast path | Single-table unique point lookups, index range/multi lookups, fused scan/filter/projection/LIMIT, and supported range aggregates | Other query shapes use general physical execution |
| Row-based execution | Supported queries that require scalar processing | Unsupported SQL returns an explicit error |
| Batch/vector execution | Contiguous groups of supported operators and expressions | Scalar evaluation is used where vector processing is unavailable |
| Parallel execution | Eligible scans, joins, aggregation, and sorting | Degree of parallelism and ordering requirements constrain worker use |

All execution modes preserve SQL values, NULL handling, errors, exact decimal
arithmetic, time-zone rules, and collation semantics. Selecting another mode
does not enable otherwise unsupported SQL.

For a searched `CASE` with integer literal results, a mixed string and
numeric comparison can use scalar conversion inside a compiled projection.
The executor evaluates conditions in order and skips unneeded comparisons,
preserving short-circuit behavior and conversion warnings.

### Errors and Resource Limits

Unsupported SQL returns an explicit error. Evaluation failures, I/O errors,
corruption, and quota failures are reported rather than converted into NULLs
or empty results.

Query memory is governed by shared and per-query budgets. Spillable operators
can move intermediate data to temporary files at a memory soft watermark.
When required memory cannot be admitted, the query returns MySQL error
1037/HY001. Temporary-disk quotas can also cause an explicit error.

See [Server Limits](limits.md) and [Configuration](configuration.md) for
budgets and configurable ranges.

### Statement Context and Streams

All workers of a statement share its parameters, session settings, snapshot,
partition pruning, cancellation, deadline, and resource budgets. Streaming
operators deliver bounded batches so that results can be consumed incrementally.
Parallel lookups preserve required ordering even when reads complete out of order,
and partition pruning is consistent across all workers.

A query that finishes, fails, reaches a limit, or is cancelled releases its
workers, temporary files, and memory reservations. Cancellation and timeouts
are checked during execution; they do not leave detached query work running.

### Vectorization Boundaries

`WB_VECTORIZED=off|on|auto` controls scalar versus vector processing without
changing the physical plan topology:

- `off` uses scalar expression and aggregate processing within the batch
  pipeline. It does not force every query through a row-based executor.
- `on` and `auto` use typed vector processing where supported and scalar
  processing for other expressions.
- Queries can cross row/batch boundaries as required by their operators.

Results and SQL semantics remain consistent across these modes. To inspect
the chosen operators and runtime behavior, use `EXPLAIN` or `EXPLAIN ANALYZE`.

### Columns and Runtime Statistics

Qualified and unqualified column names follow the same resolution rules
across execution modes. Ambiguous references return errors. Aliases retain
their SQL scope and do not change meaning when execution is parallelized.

`EXPLAIN ANALYZE` attributes runtime statistics to the corresponding physical
plan nodes. Compare estimated and actual rows to identify expensive scans,
join fanout, and unexpected materialization.

### Blocking Operators and Spill

Sort, Hash Join build, Hash Aggregate, DISTINCT, window partitioning, and
materialized set operations or CTEs may retain intermediate state before
returning results. Supported operators spill to disk when memory is limited;
blocking execution does not require the entire input to stay resident.

A chained row hash aggregate with non-repeatable input evaluates its keys
and arguments once and spills them before grouping. Optional subquery
memoization shares a retention allowance of one quarter of the query
budget. A statement-constant table-function argument must keep its value
and uses a mandatory reservation.

JSON_TABLE walks nested paths on demand and retains document-relative
match ranges. Large unordered GRAPH_TABLE projections without DISTINCT
can spill their SQL output. Graph traversal, ordering and deduplication
can still require blocking work before the first row.

Sort evaluates ORDER BY expressions before comparing keys. Hash Join may
partition its build input for disk replay. If an oversized partition cannot
be reduced further, configuration determines whether execution retries with
a bounded build or returns an error. Corrupted spill data and disk quota
failures return explicit errors.

Temporary files and retained state are released on success, failure,
cancellation, or early consumer exit. Consult [Configuration](configuration.md)
for spill limits and the plan diagnostics below.

## How to Read and Diagnose Plans

### EXPLAIN Formats

```sql
EXPLAIN SELECT * FROM orders WHERE customer_id = 42;

EXPLAIN FORMAT=TREE
SELECT customer_id, COUNT(*)
FROM orders
WHERE created_at >= '2026-01-01'
GROUP BY customer_id
ORDER BY COUNT(*) DESC
LIMIT 20;

EXPLAIN FORMAT=JSON
SELECT * FROM a JOIN b ON a.id = b.a_id;

EXPLAIN ANALYZE
SELECT * FROM orders WHERE customer_id = 42;
```

- TRADITIONAL is suited to quickly confirming access type, possible keys,
  chosen key, rows, filtered, and Extra. For independent inline derived
  joins, it shows the planned base-table access and lists the derived
  producer separately. Use `EXPLAIN ANALYZE FORMAT=TREE` for actual
  operator statistics on these joins.
- TREE is suited to confirming operator parent-child relationships, join
  build/probe sides, and sort/aggregation/parallelism boundaries.
- JSON is suited to inspecting structured costs, estimate sources, memory/
  spill estimates, and machine processing.
- ANALYZE actually executes the SQL and adds observations such as actual rows,
  loops, first-row/completion times, query wall time, operator-self I/O,
  spill, and runtime filter rejections; used on DML, it really modifies data.
  The instrumentation follows the same cache, compilation, vectorization, and
  parallel routing as ordinary statements and does not participate in plan
  selection.

When reading a plan, answer four questions from leaf to root:

1. Does each scan's `access_rows` match the filtering selectivity, and does
   the scan use the expected partition/index?
2. Does the join order reduce intermediate results first, and do the
   algorithm and build side match the cardinality, indexes, and widths?
3. Do ORDER BY/GROUP BY/DISTINCT reuse an existing order, or do they produce
   the necessary blocking operators?
4. At which lowest node do estimates and actuals start to diverge noticeably?
   Fixes should usually start from that node's statistics, predicate
   estimation, or constraint modeling rather than force-hinting the topmost
   operator.

### Optimizer Trace

When you need to understand "why a candidate lost", enable the bounded
optimizer trace:

```sql
SET optimizer_trace = 'enabled=on';

SELECT customer_id, COUNT(*)
FROM orders
GROUP BY customer_id;

SELECT QUERY, TRACE, MISSING_BYTES_BEYOND_MAX_MEM_SIZE
FROM information_schema.optimizer_trace;
```

The trace records at most 256 events and 1 MiB of JSON, covering candidate
costs, join enumeration, aggregation selection, final plan properties, and
truncation information. Querying the trace table itself does not overwrite the
trace of the previous statement under examination.

### Common Troubleshooting Order

1. Confirm SQL semantics, parameter values, hint warnings, and session
   variables.
2. Run or check `ANALYZE` on the involved tables and compare estimated/actual
   rows.
3. Use JSON to inspect each scan's `rows`, `access_rows`, width, I/O, and
   spill estimates.
4. Use the trace to determine whether a candidate was never generated,
   rejected as semantically illegal, or lost the cost comparison.
5. Diff results between `WB_VECTORIZED=off` and the default mode to separate
   planning problems from kernel problems.
6. If necessary, compare alternative plans with hints and record the query,
   statistics, session settings, and EXPLAIN output when reporting a problem.

Use [operations troubleshooting](operations-troubleshooting.md) for symptom-based queries, counter interpretation and next actions.
