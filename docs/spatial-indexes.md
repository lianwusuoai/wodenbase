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
compares constant windows using the root and up to four additional pages per estimate. It keeps one window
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
[`ST_DWithin`](function/spatial/st_dwithin.md) and upper bounds on
two-argument `ST_Distance`. Both the indexed column and the constant or
bound probe can use any geometry subtype in the same planar SRS.

```sql
ANALYZE TABLE places;
EXPLAIN SELECT id FROM places
WHERE ST_DWithin(location, ST_GeomFromText('LINESTRING(2 4,8 4)'), 1);
EXPLAIN SELECT id FROM places
WHERE ST_Distance(location, POINT(5, 5)) <= 2;
EXPLAIN SELECT id FROM places
ORDER BY ST_Distance(location, POINT(5, 5)), id LIMIT 10;
```

- A standalone or leading `ST_DWithin` predicate or distance upper bound
  (`<` or `<=`, including reversed comparisons) can use a constant or bound
  numeric radius. The executor expands the probe envelope in all directions,
  rounds outward and checks exact distances for visible candidates. Both operand orders are supported. A large window
  can make a sequential scan cheaper. When a binary spatial predicate
  drives the scan and a distance bound on the same column is its only
  additional conjunct, the batch executor can decode each candidate once
  for both checks. The two predicates may match different components.
- An ascending distance order around a nonempty geometry with a small LIMIT on an analyzed
  table can use best-first R-tree nearest-neighbor search.
  The traversal prioritizes the minimum possible distance to each envelope.
  Once K distinct visible rows have been scored (K is `LIMIT + OFFSET`),
  the Kth exact distance sets a decreasing upper bound. Only lower bounds
  strictly above it may be pruned. Empty geometries sort first as NULL,
  including when the origin is far from the query geometry. For a simple
  non-null signed integer secondary column the executor can break ties
  during ranking. When these keys cover the entire order, TopK emits
  the retained visible rows in exact distance order without reading the
  winners again or evaluating the distance a second time for sorting.
  An independent expression in the SELECT list can still require evaluation.
  For other ordering suffixes, all rows tied on the evaluated key prefix
  reach the normal SQL sort. Use a unique secondary key for deterministic ties.
  This path requires one table, simple projections, and a full spatial
  index. Eligible integer comparisons combined with AND can be tested
  before ranking. A range over an indexed column on a nonpartitioned
  table can retain its B-tree path. A forced spatial index can also
  serve a range without an equality. On partitioned tables each local
  search retains a sufficient prefix including ties and keeps its physical
  partition ID. Once completed partitions supply K visible rows that pass
  the filter, the Kth exact distance also bounds searches in later partitions.
  Only strictly larger distances can be excluded by this shared bound.
  Equal distances remain eligible for secondary ordering, even when the
  boundary is zero. This can save work when nearby partitions are visited
  early. Filtered and partitioned searches retain the final TopK.
  A failed local search falls back before publishing partial results.
  A LATERAL subquery can bind the probe from a geometry in the outer row. An unsafe read view, concurrent index repair, or excessive
  candidate work can cause a fallback to a complete scan.
- `EXPLAIN` identifies these access paths with `Distance radius` and
  `R-tree KNN`. Eligibility is checked again at execution
  for bound operands. Geographic SRS, distances with an explicit unit,
  and unsupported query shapes retain normal SQL evaluation
  and diagnostics. These paths do not require a new index format.

## WGS84 radius searches

A full spatial index on a NOT NULL geometry column with explicit SRID 4326
can service [ST_IntersectsSpheroid](function/spatial/st_intersectsspheroid.md),
[ST_DWithinSpheroid](function/spatial/st_dwithinspheroid.md),
upper bounds on [ST_DistanceSpheroid](function/spatial/st_distancespheroid.md),
and an ascending distance order with a small LIMIT. The same rules for
simple projections, filters and tie handling apply as for planar KNN.

```sql
CREATE TABLE tracks (
    id INT PRIMARY KEY, g GEOMETRY NOT NULL SRID 4326, SPATIAL KEY sp(g)
);
INSERT INTO tracks VALUES
    (1, ST_GeomFromText('LINESTRING(60 -45,60 45)',4326));
ANALYZE TABLE tracks;
SELECT id FROM tracks
WHERE ST_DWithinSpheroid(g, ST_GeomFromText('POINT(67.792346 0)',4326), 1);
SELECT id FROM tracks
ORDER BY ST_DistanceSpheroid(g, ST_GeomFromText('POINT(61 0)',4326)), id
LIMIT 5;
```

WKT uses latitude first by default. Radius and distance are in metres.
A leading distance condition in a join can take its geometry and radius
from the driving row. Eligible prepared statements bind these values anew.
The optimizer may prefer a complete scan on small inputs or broad windows.

For a fixed radius and center the optimizer samples up to four local
trees weighted by partition row estimates. A window crossing the
antimeridian can contribute two intervals to the estimated cost.
Estimates do not remove candidates. ST_IntersectsSpheroid uses a
conservative 0.00001 m search followed by the spherical predicate.

The R-tree still stores vertex bounds. During traversal, geographic scans
allow for the curvature of edges, wrapped longitudes and polar regions.
A wide stored box can force inspection of an entire subtree. Visible
candidates undergo the distance predicate. For a Boolean radius test,
the engine can bound the spheroid distance between the selected locations
using their central angle and conservative curvature radii. It uses the
full inverse calculation whenever the expanded interval touches the
threshold. Distance values and KNN scores always use the full calculation.
Eligible column-first radius
scans and simple joins prepare the probe once per execution or driving row.
The batch reader sorts and deduplicates candidate IDs within a partition
and retries through MVCC if direct column decoding cannot serve the read view.
Other predicates retain scalar rechecks. EWKT and EWKB constructors with
constant or parameter arguments can supply the probe.

For batched range checks, EXPLAIN ANALYZE tree output can include
`spatial_pages` (tree node visits), `spatial_candidates` (before deduplication),
`spatial_decoded` and `spatial_exact` (non-NULL geometry lanes and predicate
checks), `spatial_binding_fallbacks` and `spatial_mvcc_retries`. A cold page
or an older layout can also trigger a retry. Identical consecutive visible
geometries can share a Boolean geographic result within one batch for
the same probe. These lanes still count toward spatial_decoded.

KNN first checks the latitude gap, then uses a conservative lower bound
on the spherical arc length converted to metres. The search prepares the
probe once for repeated edge comparisons and ranks visible rows by spheroid
distance. The cutoff only tightens after enough eligible rows have been
scored. Equal lower bounds remain eligible for tie breaking.
These paths work with existing indexes and require no rebuild.
Ordinary ST_Distance and ST_DWithin retain their planar semantics.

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

A leading `ST_DWithin` or upper bound on two-argument `ST_Distance`
can also drive a join. A nonnegative constant, parameter or outer column expands
each outer geometry's envelope before the lookup. A NULL or empty outer
geometry cannot match. A NULL radius cannot match. Other expressions use ordinary SQL evaluation.

```sql
EXPLAIN FORMAT=TREE
SELECT p.id, r.id FROM regions r LEFT JOIN places p
    ON ST_DWithin(p.location, r.boundary, 2);
```

Look for `Spatial index nested loop` and an `outer column` window in the
tree. This path targets a leading positive spatial predicate between two
columns, such as `ST_Intersects`, `ST_Contains`, `ST_Within` or
`MBRIntersects`. The indexed input must be eligible for a plain scan and
have a non-partial spatial index with an explicit planar SRID for these
planar operators. The WGS84 operators above use SRID 4326. Disjoint predicates
and full outer joins use other join paths.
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

Updates and deletes can edit several entries on the same leaf together.
The engine checks each entry again under the leaf latch. A replacement
outside the leaf's cover uses the regular insertion path. Removing an empty
leaf still requires a structural change.

Before publishing a page, the engine links one or more `SpatialIndexUndo`
records into the transaction's WAL chain. Each record retains the existing
limit of 16 operations. A single leaf edit can cover up to 64 operations,
with each old key retained for snapshot readers and replica visibility.
A redo-only `SpatialPageBatch` then stores complete after-images, including
structural changes. Live rollback uses row undo;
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
