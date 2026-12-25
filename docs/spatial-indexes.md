# Spatial indexes

A SPATIAL index is a persistent, page-backed R-tree over geometry minimum bounding
rectangles (MBRs). It is stored in an independent `.rtree` object file. There is no
secondary MBR B-tree and no in-memory tree to rebuild after restart.

```sql
CREATE TABLE places (
    id BIGINT PRIMARY KEY,
    location POINT NOT NULL SRID 0,
    SPATIAL KEY location_idx (location)
);
INSERT INTO places VALUES (1, ST_GeomFromText('POINT(5 5)', 0));
EXPLAIN SELECT id FROM places
WHERE MBRIntersects(location,
    ST_GeomFromText('POLYGON((0 0,10 0,10 10,0 10,0 0))', 0));
```

A spatial index requires one non-null geometry column. Unique, expression, prefix,
and descending spatial key parts are rejected. Ordinary nonunique geometry keys
also create SPATIAL indexes; primary and unique geometry keys retain byte-equality
B-tree semantics. An explicit column SRID is required
for spatial range access. `CREATE SPATIAL INDEX` and `ALTER TABLE ... ADD SPATIAL INDEX`
both use the existing index DDL lifecycle; unsupported online lock modes return errors.

SPATIAL indexes support [partial membership](partial-indexes.md) through a
trailing `WHERE` predicate. The query must imply that predicate before the
optimizer uses the tree; spatial candidate and residual checks still apply.

## Queries and transactions

The optimizer recognizes supported MBR and exact spatial predicates over an indexed
column and a constant or execution-time geometry. The R-tree returns candidates;
MVCC heap reads and the complete WHERE predicate determine the result. Prepared probes
are rebound on each execution. For eligible AND predicates the optimizer
compares constant windows using bounded page sampling. It keeps one window
and rechecks the predicates because one geometry can span disjoint windows.
Empty geometries use an origin key, so exact equality still requires a
residual check. Invalid geometry bytes and unresolved SRIDs fail key creation. Geometry arguments and column assignments accept
validated internal SRID+WKB bytes carried as a binary or character parameter;
UTF-8 validity does not change geometry decoding. MBR overlaps also handles
degenerate boxes (lines), while boundary-only touches remain distinct. Partition pruning selects the physical indexes to probe,
and each candidate retains its partition identity during heap access. A single
deterministic spatial predicate can use vectorized batches. The executor
binds the exact probe once, sorts and deduplicates candidate row IDs per
partition, and rechecks visible geometries after page-ordered heap reads.
Additional filters and small streaming row goals use the cursor path, allowing
an eligible LIMIT to stop navigation early. Use ORDER BY for a defined order.

A memory-governed row locator accelerates repeated-MBR maintenance; it is
derived from persistent pages and is optional under memory pressure. Only
a complete locator is published. Physical replay invalidates cached locations.

Inserts, updates, deletes, and rollback maintain the tree as part of ordinary row
mutation. Old-key visibility repair and historical index entries preserve snapshot
reads when geometry positions change. Spatial indexing preserves the SQL function
semantics and does not add geographic projection.

## Planar distance searches

For a NOT NULL column with a fixed planar SRID, a full spatial index can serve
a two-argument `ST_Distance` between a geometry column and a constant or
bound point of the same SRID. The column can hold any geometry subtype.

```sql
ANALYZE TABLE places;
EXPLAIN SELECT id FROM places
WHERE ST_Distance(location, POINT(5, 5)) <= 2;
EXPLAIN SELECT id FROM places
ORDER BY ST_Distance(location, POINT(5, 5)), id LIMIT 10;
```

- A standalone upper bound (`<` or `<=`, including reversed comparisons)
  can use an outward-rounded rectangle. The executor checks exact distances
  for visible candidates. Both operand orders are supported. A large window
  can make a sequential scan cheaper. When a binary spatial predicate
  drives the scan and a distance bound on the same column is its only
  additional conjunct, the batch executor can decode each candidate once
  for both checks. The two predicates may match different components.
- An ascending distance order with a small LIMIT on an analyzed,
  nonpartitioned table can use best-first R-tree nearest-neighbor search.
  The traversal prioritizes the minimum possible distance to each envelope.
  Once K distinct visible rows have been scored (K is `LIMIT + OFFSET`),
  the Kth exact distance sets a decreasing upper bound. Only lower bounds
  strictly above it may be pruned. Empty geometries sort first as NULL,
  including when the origin is far from the query point. For a simple
  non-null signed integer secondary column the executor can break ties
  during ranking. When these keys cover the entire order, TopK emits
  the retained visible rows in exact distance order without reading the
  winners again or evaluating the distance a second time for sorting.
  An independent expression in the SELECT list can still require evaluation.
  For other ordering suffixes, all rows tied on the evaluated key prefix
  reach the normal SQL sort. Use a unique secondary key for deterministic ties.
  This path requires one unfiltered table, simple projections, and a full
  spatial index. An unsafe read view, concurrent index repair, or excessive
  candidate work can cause a fallback to a complete scan.
- `EXPLAIN` identifies these access paths with `Distance radius` and
  `R-tree KNN`. Eligibility is checked again at execution
  for bound operands. Geographic SRS, distances with an explicit unit,
  nonpoint probes and unsupported query shapes retain normal SQL evaluation
  and diagnostics. These paths do not require a new index format.

## Spatial joins

An inner join can use either input's R-tree. A left or right outer join can
use an R-tree on the non-preserved input. For each driving row the executor
uses its geometry's bounding rectangle to find candidates, reads visible
rows and rechecks the complete `ON` expression. Multiple matching areas
produce separate results. An outer row with no exact match is preserved
where required by the join type.

```sql
CREATE TABLE regions (id BIGINT PRIMARY KEY, boundary POLYGON SRID 0);
INSERT INTO regions VALUES
    (1, ST_GeomFromText('POLYGON((0 0,10 0,10 10,0 10,0 0))', 0));
EXPLAIN FORMAT=TREE
SELECT p.id, r.id FROM places p JOIN regions r
    ON ST_Intersects(p.location, r.boundary);
```

Look for `Spatial index nested loop` and an `outer column` window in the
tree. This path targets a leading positive spatial predicate between two
columns, such as `ST_Intersects`, `ST_Contains`, `ST_Within` or
`MBRIntersects`. The indexed input must be eligible for a plain scan and
have a non-partial spatial index with an explicit planar SRID. Geographic
indexes, disjoint predicates and full outer joins use other join paths.
An index on a large table is most useful when each window intersects only a
small fraction of its rows. For an unfiltered, in-memory materialized driving
relation and an unpartitioned index, the planner can sample up to four
windows and keep a regular join when the estimated overlap is high.
An `EXPLAIN` that runs before materialization may lack these samples.

For a vectorized inner join with a single supported spatial predicate, the
executor can collect candidate row IDs for one driving geometry and one
physical partition at a time. Sorting these IDs groups heap reads by page
and removes duplicates from visibility repairs. It preserves matches from
different driving rows. The executor decodes visible rows into column batches
and reuses the driving geometry during exact checks. When a batch cannot
be decoded directly, it is retried through the snapshot-aware heap reader.
Small streaming row goals, outer joins and additional join conditions keep
the cursor path. Use an explicit `ORDER BY` when result order matters.

## Storage, recovery, and backup

Tree pages are 16 KiB and share the buffer pool, checksums, and WAL-before-data rules
with other persistent pages. Internal entries contain an MBR and child page ID;
leaf entries contain an MBR and RowId. Root, tree height, stable index ID, and free-page state are persistent.

A transactional modification first links a `SpatialIndexUndo` logical inverse into
its transaction's WAL chain. A redo-only `SpatialPageBatch` then stores compressed
complete after-images, including structural changes. Live rollback uses row undo;
startup recovery applies the WAL inverse and writes a `SpatialIndexClr` backward
cursor. This allows recovery to finish interrupted compensation without loading the
catalog or scanning the heap. Rollback never restores a shared tree page to another
transaction's old image. Native replicas apply the same page batches. Backup and immutable snapshot images
include `.rtree` files, rather than rebuilding them from heap data.

Startup opens metadata and necessary pages; the first query reads relevant tree pages
on demand. With startup index validation enabled, writable startup rebuilds
missing, incompatible, or fenced spatial
indexes from the authoritative heap. A corruption detected during execution fences
that index and returns an explicit read error; heap writes and unrelated queries
remain available. Restart completes the derived-index repair. Immutable images
require repair in a writable preparation stage before sealing. Rebuild intent
remains durable until the complete replacement is flushed.
Explicit index creation or recreation builds a new tree; large builds use bounded
sort tiles and spill intermediate levels to temporary storage.

Geographic POINT predicates are supported where the GIS function supports them.
Geographic MBR predicates involving non-point geometries return an explicit
unsupported-SRS error; geodesic envelopes are not implemented, and Cartesian
bounds are not used as an approximation.
