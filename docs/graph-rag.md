# Property graphs and GraphRAG

Store a property graph alongside relational tables in a wodenbase database.
Use the same MySQL client connection for GQL, SQL and transaction control.
[GRAPH_TABLE](#use-a-graph-as-a-sql-table) lets you join paths to business
records or [expand vector matches into related passages](#retrieve-passages-in-one-snapshot).

A graph contains nodes, directed and undirected edges, labels, and scalar properties. Parallel
edges and self-loops have distinct identities. Graph names are
case-insensitive ASCII identifiers up to 51 bytes. Labels and property names
are case-sensitive.

For a runnable MySQL Connector/J example covering parameterized node and edge
writes, GQL and `GRAPH_TABLE` reads, commit/rollback, savepoints, and visibility
across two connections, see the
[Java property graph example](../examples/README.md#java-property-graph-example).

Run the example in a fresh `test` database with autocommit on and session
binary logging off. The traversal follows the citation from `p1` to `p2`
and returns `p2` at one hop. See [transaction rules](#transactions-and-privileges)
for graph writes and DDL.

```sql
CREATE GRAPH knowledge ANY PROPERTY GRAPH;
SESSION SET GRAPH knowledge;
CREATE UNIQUE GRAPH INDEX entity_key ON knowledge NODE LABEL Entity (key STRING);

INSERT (source:Entity & Passage {key: 'p1'}),
       (target:Entity & Passage {key: 'p2'}),
       (source)-[:CITES {reference: 'guide'}]->(target);

MATCH p = TRAIL (start:Entity {key: 'p1'})-[:CITES]->{1,3}(related:Passage)
RETURN DISTINCT CAST(related.key AS STRING) AS passage_key,
                PATH_LENGTH(p) AS hops
ORDER BY hops, passage_key LIMIT 20;
```

## Supported GQL subset

The syntax follows [ISO/IEC 39075:2024](https://www.iso.org/standard/76120.html)
and its [technical corrigendum](https://www.iso.org/standard/93701.html).
The table describes the supported forms. Unsupported forms return a syntax or
feature error.

| Area | Supported forms |
| --- | --- |
| Graph catalog and session | `SHOW GRAPHS`, `CREATE GRAPH`, `DROP GRAPH`, `SESSION SET GRAPH`, `SESSION RESET GRAPH`. Graph names resolve in the selected MySQL database. A graph selection stays attached to its original object identity. Select the replacement explicitly after dropping and recreating a graph. |
| Graph updates | [Node MERGE](graph-queries.md#merge-by-a-unique-key) and [edge MERGE](graph-queries.md#merge-an-edge-between-bound-nodes) by unique key. Node and edge `INSERT`, including edges between nodes bound in a preceding `MATCH`. `SET` and `REMOVE` support individual labels and properties. `DELETE` rejects nodes with incident edges. `DETACH DELETE` removes those edges in the same statement. |
| Patterns | `MATCH`, `OPTIONAL MATCH`, comma-separated and consecutive patterns, named paths, conjunctive labels, inline properties and predicates. Match edges with `-[e]->`, `<-[e]-`, `-[e]-`, or `~[e]~` for outgoing, incoming, any direction, or undirected, respectively. |
| Traversal | Bounded `{n}` or `{lower,upper}` quantifiers after an edge pattern. `WALK` allows repeated elements, `TRAIL` forbids repeated edges, and `ACYCLIC` forbids repeated nodes. `ANY SHORTEST` selects one minimum-hop path per endpoint pair after applying inline predicates. The matching clause's trailing `WHERE` filters the selected paths. See [weighted and top-K paths](graph-queries.md#rank-bounded-paths). |
| Input and results | Scalar literals, graph properties, comparisons, Boolean predicates, `IN`, `NOT IN`, short-circuit `COALESCE`, `FOR name IN [values]` with scalars or records, `FOR name IN JSON(?)`, grouped aggregates, `RETURN`, `DISTINCT`, `ORDER BY`, `LIMIT`, [per-input limits](graph-queries.md#use-sql-rows-as-traversal-seeds), `ELEMENT_ID`, `PATH_LENGTH`, `PATH_COST`, `PATH_NODE_ID`, `PATH_EDGE_ID`, and `CAST` to `STRING`, `INT64`, `FLOAT64`, or `BOOLEAN`. |

MySQL prepared statements accept positional `?` markers. wodenbase returns dynamic
properties and composite graph values as JSON. Use a scalar `CAST` for a typed
MySQL column. Element IDs are opaque strings scoped to one graph generation.
Use a business key to join graph results to document tables. Paths contain
ordered `nodes` and `edges` arrays of element IDs.

wodenbase adds `CREATE [UNIQUE] GRAPH INDEX name ON graph NODE LABEL label (property STRING)`
and `DROP GRAPH INDEX name ON graph`. An index targets one to eight distinct
properties on nodes with the specified label. Each column accepts UTF-8 strings
or signed `INT64` values. Encoded keys must fit in 512 bytes.
A missing or null key component excludes the node from that index.
Non-null values on indexed nodes must match the declared index type after
publication. Creation is online by default: concurrent readers and writers
continue during snapshot backfill and incremental catch-up. The candidate is
hidden from queries and does not enforce new constraints before publication.
Duplicate values or incompatible types in the final committed data fail the
DDL without rolling back committed business transactions. Missing and null
properties remain unindexed.

Grouped `RETURN` supports `COUNT(*)`, `COUNT(expression)` and
`COUNT(DISTINCT expression)`. The other projected expressions form the
grouping key. Both expression forms skip nulls, including the missing side of
an optional match. A grouped result can order by a projected expression,
including a repeated aggregate, or its alias.

`MIN` and `MAX` accept comparable scalar values. `SUM` and `AVG` accept
numbers. All four skip nulls and return null for empty input. The extrema
and sum use JSON columns to preserve the scalar type. Integer sums stay
exact within the signed or unsigned 64-bit result range. A floating-point
input switches the sum to double precision. `AVG` returns a double.
Incomparable inputs and overflow raise errors.

### Discover graphs and published objects

These commands require `SELECT` on the current database. They do not change
the selected graph. The three object lists show published node indexes,
edge constraints and projections visible to the statement.

```sql
SHOW GRAPHS;
SHOW GRAPH INDEXES ON knowledge;
SHOW GRAPH EDGE INDEXES ON knowledge;
SHOW GRAPH PROJECTIONS ON knowledge;
```

### Pass a batch of seeds

Use `FOR seed IN JSON(?)` with one string parameter containing a JSON array.
For example, an application can pass ranked search results without rebuilding
the prepared statement for each batch size. Array entries can be scalar values
or records with scalar fields. Order and duplicate entries are retained on
input. An empty array supplies no rows. Use an explicit output order to
preserve ranks through traversal. Malformed arrays and nested values raise
errors. The decoder and bindings share the query memory budget.

```sql
FOR seed IN JSON('[{"rank":1,"key":"p1"},{"rank":2,"key":"p2"}]')
MATCH (a:Entity {key:seed.key})-[:CITES]->(b:Passage)
RETURN CAST(seed.rank AS INT64) AS seed_rank, CAST(b.key AS STRING) AS passage
ORDER BY seed_rank, passage;
```

For a separate result limit per seed, pass a unique position with each
entry. Use that position to partition a SQL window. This example keeps the
first passage per input position, including repeated business keys.

```sql
SELECT pos, passage FROM (
  SELECT pos, passage,
         ROW_NUMBER() OVER (PARTITION BY pos ORDER BY passage, edge_id) AS rn
  FROM GRAPH_TABLE(knowledge
    FOR s IN JSON('[{"pos":1,"key":"p1"},{"pos":2,"key":"p1"}]')
    MATCH (a:Entity {key:s.key})-[e:CITES]->(b:Passage)
    COLUMNS(CAST(s.pos AS INT64) AS pos, CAST(b.key AS STRING) AS passage,
            ELEMENT_ID(e) AS edge_id)
  ) AS hits
) AS ranked
WHERE rn <= 1 ORDER BY pos;
```

The [ranked seed example](../examples/graph-rag/ranked-seeds.sql) keeps
the batch on the server. It retrieves the nearest documents with SQL, uses
`JSON_ARRAYAGG` to store their keys, positions and distances in a session
variable, then binds that variable to a prepared `GRAPH_TABLE` statement.
Both queries run in the same `REPEATABLE READ` read-only transaction. The
explicit positions preserve the ranking even if the aggregate changes the
array order. The window limit applies after graph expansion, so bound the
input batch and traversal depth as well.

Run the example in a fresh database. For the two seeds it selects passage
11 with weight 9 and passage 10 with weight 7.

```sh
mysql -h127.0.0.1 -P4837 -uroot -p test < examples/graph-rag/ranked-seeds.sql
```

### Indexes and projections for repeated traversals

A one-hop directed traversal from a list of unique indexed property values can
use an ordered range scan when the target node has an INT64 index on the first
sort property. A range predicate on that property and a small LIMIT let the
executor read targets in order, check their reverse adjacency against the
input nodes, and stop after processing ties at the limit. For example:

```sql
CREATE UNIQUE GRAPH INDEX author_id ON knowledge NODE LABEL Author (id INT64);
CREATE GRAPH INDEX published ON knowledge NODE LABEL Document (publishedAt INT64);
FOR key IN [1, 2, 3, 4] MATCH (a:Author {id:key})<-[:WRITTEN_BY]-
    (d:Document WHERE d.publishedAt < 1800000000)
RETURN d.title ORDER BY d.publishedAt DESC, d.title LIMIT 10;
```

The access path also requires a unique index on the anchor property
(`Author.id` in the example). Small input lists use forward expansion.

For repeated traversals over a large graph, use a property projection to
pack label membership, heap locations and selected scalar fields into blocks:

```sql
CREATE GRAPH PROJECTION passage_times ON knowledge NODE LABEL Passage (created, key);
CREATE GRAPH PROJECTION citation_scores ON knowledge EDGE LABEL CITES (weight);
DROP GRAPH PROJECTION citation_scores ON knowledge;
```

Projection creation is online by default. Immutable property blocks are built
from a pinned snapshot, then concurrent committed changes are replayed before
publication. After publication, inserts, property changes, label changes and
deletes maintain per-element MVCC overlays in the same transaction as the
source data. Reads merge visible overlays with the blocks, including for old
transaction snapshots. Recreating a projection is not required to cover new
or changed elements. Projections use the database memory target and may be
omitted on a particular access; ordinary graph evaluation remains the fallback.

### Online graph DDL operations

Graph index and projection creation serialize with other DDL on the same graph.
Preparation and publication retain short writer barriers; these do not imply a
lock-free DDL contract. Existing read-only snapshots can continue across
publication. The final writer fence uses a cooperative 100 ms budget and up to
64 tail-admission attempts. Synchronous I/O and scheduling can exceed that
budget; actual request latency is not a hard real-time guarantee. A build that
cannot converge, capture changes within its 64 MiB log limit, or obtain its
memory/disk reservation fails explicitly.

Use `information_schema.WB_DDL_JOBS` to inspect `GRAPH_INDEX` and
`GRAPH_PROJECTION` jobs. `TABLE_NAME` contains the logical graph name and
`OBJECT_NAME` identifies the index or projection. Progress includes captured
entries, replayed elements, peak capture bytes, cutover retries, and preparation
and publication durations. Captured entries include deferred-transaction
requeues; publication duration includes unsuccessful writer-admission attempts.

```sql
SELECT JOB_ID, OBJECT_KIND, STATE, PROGRESS_ROWS,
       CAPTURED_ENTRIES, REPLAYED_ROWS, CAPTURE_PEAK_BYTES,
       CUTOVER_RETRIES, PREPARE_US, PUBLISH_US
FROM information_schema.WB_DDL_JOBS
WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'knowledge';
```

`CANCEL DDL JOB` is accepted before the finalization gate. A failed or cancelled
candidate is hidden immediately and its records are reclaimed in batches.
Dropping a property index or projection retires its descriptor and frees its
name in the DDL transaction. Background cleanup waits for older snapshots and
removes up to 256 entries per transaction. When all 128 queue slots are in use,
the drop performs cleanup in its own transaction. Restart discards incomplete
builds and finishes committed retirements using the remaining owner keys. Physical replica replay and read-only backup queries do not
perform local candidate cleanup.

These layouts require graph storage format v2. Older stores are rejected by
the storage format check and must be re-imported; there is no implicit upgrade.

## Transactions and privileges

Graph statements participate in the connection's SQL transaction. They support
autocommit, explicit transactions, and savepoints at `READ COMMITTED`,
`REPEATABLE READ`, and `SERIALIZABLE`. Graph DDL requires autocommit outside an
active transaction. Drop a graph explicitly before dropping its database.

The server uses the database-level SQL privileges for the equivalent
operations, including `CREATE`, `DROP`, `INDEX`, `SELECT`, `INSERT`,
`UPDATE`, and `DELETE`. Combined graph statements need the privileges for
each clause. Graph writes require the session's MySQL binary logging to
be off. wodenbase stores graph data in the same heap, index, WAL, and undo formats
as other transactional data.

Each path pattern can span up to 16 hops. Each GQL program or `GRAPH_TABLE`
source has a limit of one million examined adjacency entries. Queries also
check a memory budget and a deadline.

### Concurrent changes and deletion

For a single-node `MATCH` followed by `SET`, `REMOVE` or `DELETE`, the server
locks mutation targets and rechecks the match against the current row after a
concurrent change. A node that no longer matches is skipped. In a more complex
match, a conflicting change to a target can raise error 1020 and roll back
the statement. Re-evaluate the operation before retrying. At `SERIALIZABLE`,
a program containing `MATCH` takes a shared table lock before matching, even
when the same program writes. Concurrent writers can wait or encounter the
usual deadlock or timeout errors.

Deletion turns bindings to the removed element into nulls in subsequent
clauses, including aliases, paths and edge groups containing it. This also
applies to incident edges removed by `DETACH DELETE`. A new mandatory match
on a null binding produces no rows.

## Use a graph as a SQL table

`GRAPH_TABLE` brings the existing read-only graph language into a MySQL
`FROM` or `JOIN` clause. The explicit graph name can be qualified as
`database.graph` and does not change the session's GQL graph selection.

```sql
SELECT g.passage_key, MIN(g.hops) AS hops
FROM GRAPH_TABLE (
  knowledge
  MATCH p = TRAIL (a IS Entity WHERE a.key = 'p1')
              -[IS CITES]->{1,3}(b IS Passage)
  COLUMNS (CAST(b.key AS STRING) AS passage_key, PATH_LENGTH(p) AS hops)
) AS g
GROUP BY g.passage_key
ORDER BY hops, g.passage_key
LIMIT 20;
```

`COLUMNS (...)` names the projection. A simple property reference takes its
property name by default. Other expressions require an `AS` alias. You
can also use the GQL `RETURN [DISTINCT] ... [ORDER BY ...] [LIMIT ...]`
projection. The table alias defaults to the graph name. Scalar casts expose
typed SQL columns. Dynamic properties and graph values are returned as JSON.

Use SQL joins, CTEs or derived tables to combine graph results with relational
data. The source uses the outer statement's transaction view and requires
`SELECT` on the graph's database. Existing graph traversal limits apply to
each graph source. The enclosing SQL statement shares its query memory budget
and deadline with those sources. Bind `?` markers in textual order across
the whole SQL statement. Graph seeds can come from literals, parameters, or an
[independent SQL SELECT](graph-queries.md#use-sql-rows-as-traversal-seeds). Graph writes and references to outer SQL columns inside the
graph program are unsupported. `EXPLAIN FORMAT=TREE` or `JSON` reports
the graph scan, match shape, traversal bounds and result operations.
`EXPLAIN ANALYZE` runs the query and reports [graph runtime counters](graph-queries.md#measure-a-graph-scan). For a simple node scan, an integer equality
on a `CAST(... AS INT64)` column can use a visible INT64 property index.
Small `IN` lists of up to 128 compatible keys may use multiple unique index
probes. The outer SQL predicate still checks the result. A simple read-only
`LIMIT` can stop enumeration of literal `FOR` combinations, a single label
scan or a labeled one-hop traversal early when the output is safe to truncate. Blocking operations
such as a full sort can still require large intermediate results.

See the [four-branch RRF example](hybrid-search.md#fuse-a-live-graph-branch)
for a single statement that also searches text and vectors.

## Retrieve passages in one snapshot

From the repository root, build and start wodenbase on an unused local port
with a fresh data directory:

```sh
cargo build --locked --bin wodenbase
./target/debug/wodenbase --port 4837 \
  --data-dir /tmp/mydb/graph-rag-example/data
```

In another terminal, install `mysql-connector-python` in a Python environment
and run the example from the same checkout:

```sh
python examples/graph-rag/retrieve.py --port 4837
```

The script defaults to database `test` and the local bootstrap credentials
`root`/`root`. Set `MYSQL_USER` and `MYSQL_PASSWORD` for another account, and
use `--database` to select an existing disposable database. These are the
example script's inputs; the server's startup password setting remains
`WB_ROOT_PASSWORD`. Graph writes require binary logging to be disabled for the
session; use a fresh server with the default `log_bin=OFF` for this rehearsal.

The example creates a graph, a document table, and a vector index. It opens a
`REPEATABLE READ` read-only transaction, retrieves vector seeds with SQL,
expands those seeds with one JSON array parameter in GQL, and fetches document passages and
citations with SQL. It uses fixed vectors and runs without external model
services. The data is intentionally small, so the vector optimizer may choose
an exact scan. The example uses fixed object names and expects a fresh
database.

To copy a graph between running instances, see [logical graph archives](graph-queries.md#copy-a-logical-graph).

## Offline graph import

Use `wodenbase graph-import` to initialize a new data directory from delimited
node and edge files. The importer builds the graph and its indexes before
publishing the store. Start the server on the directory after the import exits
successfully.

The import report includes the heap size and each index's stored size, key
count, and estimated sort memory. The graph stores edge label names in an
immutable dictionary and keeps their IDs in the edge row. Each directional
adjacency index supports both typed and untyped walks. Property indexes
point directly to node rows. Nodes, edges, and label memberships use compact
heap layouts tailored to their stored fields. Element and endpoint IDs
use four bytes when they fit, with a wider layout for larger IDs. Graphs
created with the earlier storage layout need to be re-imported.

```sh
wodenbase graph-import graph.json --data-dir /srv/wodenbase/graph-data --workers 8
wodenbase --data-dir /srv/wodenbase/graph-data
```

To validate input before publishing, run a full import into a temporary
directory. This command prints the import report or fails with the importer's
error. It removes its temporary store on exit. Allow space and time for a
complete build. The working directory must exist.

```sh
mkdir -p /tmp/mydb/graph-check
python3 scripts/graph_import_check.py graph.json \
  --binary ./target/release/wodenbase --work-dir /tmp/mydb/graph-check
```

The destination for a persistent import must be new and its parent must exist.
Relative file paths resolve from the manifest directory. Each input file has
one header line. Column offsets start at zero. The delimiter is one printable
ASCII character. Fields are literal and line breaks delimit records. A field
may contain quotes. Delimiters and line breaks inside fields are unsupported.

```json
{
  "database": "test",
  "graph": "social",
  "delimiter": "|",
  "nodes": [
    {
      "id": {"namespace": "people", "column": 0},
      "source": {
        "path": "people.txt",
        "labels": ["Person"],
        "properties": [
          {"column": 0, "name": "id", "kind": "int64"},
          {"column": 1, "name": "name", "kind": "string"}
        ]
      }
    }
  ],
  "edges": [
    {
      "from": {"namespace": "people", "column": 0},
      "to": {"namespace": "people", "column": 1},
      "source": {"path": "follows.txt", "labels": ["FOLLOWS"]}
    }
  ],
  "indexes": [
    {
      "name": "person_id",
      "spec": {"label": "Person", "property": "id", "kind": "Int64", "unique": true}
    }
  ]
}
```

Node keys are nonempty and unique within each namespace. Edge endpoints
resolve against the exact input key bytes in the named namespace. Set
`"undirected": true` on an edge input to import undirected edges. A source
can provide an additional label with
`"label_column": {"column": 2, "values": {"vip": "VIP", "regular": "Regular"}}`.

Property types include `string`, `int64`, `u_int64`, `float64`, and
`boolean`. Boolean fields accept `true`, `false`, `1`, and `0`. Set
`"empty_as_null": true` on a property to map an empty field to null.
An encoded element must fit in one heap page. Index types are `Int64`
and `String`. For a compound index use `"kind":"Composite"`, an empty
`property` and a `parts` array of ordered pairs such as
`[["tenant","Int64"],["code","String"]]`. Duplicate keys for a unique index fail the import. The
command writes JSON with total node and edge counts, per-file counts,
and elapsed time for construction and publication.

## Benchmark indexed traversal

The benchmark compares complete 1–3 hop result multisets on a seeded,
degree-skewed graph against indexed SQL joins over the same edges. It reports
P50 and P95 for one and sixteen clients in separate hotspot and mixed-degree
runs. It also times graph and SQL ingestion. On a fresh local release instance,
load the default one million nodes and ten million edges:

```sh
python scripts/graph_rag_bench.py load --port 4837 --data-dir /tmp/mydb/graph-bench
python scripts/graph_rag_bench.py measure --port 4837
```

For first-touch measurements, restart the server between load and measure.
The repeated pass reuses the same seeds. The operating system can retain file
pages across a process restart. Pass `--server-pid` to sample resident memory.

For a numeric edge range predicate, use [online range DDL](graph-queries.md#index-an-edge-range)
or add a manifest entry such as
`"edge_ranges": [{"direction":"in","property":"timestamp"}]`. Use `out` for
outgoing traversal. Each entry adds a sparse B-tree, maintained on writes,
over the anchor and the numeric JSON property. The executor checks the
original value and edge label in the reader's snapshot. Include its build
time and storage when comparing access paths.

GQL supports `value IN [expression, ...]` and `element IS [NOT] LABELED label`.
A constant endpoint set on an element ID or unique indexed node property can
filter a traversal before property materialization. A missing value in a
nonempty list yields NULL when no comparison is true. An empty list yields
false. For a single labeled variable-length edge with both endpoints bound,
`ANY SHORTEST` can search from both ends within the declared hop bounds.
