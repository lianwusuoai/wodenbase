# wodenbase

**A high-performance MySQL-compatible database for HTAP and AI agents.**

Run transactions, analytics and AI retrieval on the same business data.

[GitHub repository](https://github.com/yzsind/wodenbase) ·
[Docker Hub](https://hub.docker.com/r/ninedata/wodenbase) ·
[Documentation](https://github.com/yzsind/wodenbase/blob/main/docs/README.md) ·
[Docker deployment guide](https://github.com/yzsind/wodenbase/blob/main/docs/docker.md) ·
[Releases](https://github.com/yzsind/wodenbase/releases)

Built in Rust, wodenbase aims to be **the best replacement and upgrade for MySQL**.
Its MySQL protocol and SQL compatibility are designed to let **most applications
migrate without code changes**. The same SQL connection gives you access to
parallel analytics, vector search, property graphs and extensions such as
`RETURNING`, sequences and partial indexes.

[Start the container](#quick-start) · [Try vector search](#try-vector-search) ·
[Explore graph queries](#try-graph-retrieval) · [See performance results](#performance-overview)

**Benchmark highlights** · [1.33 million point queries/s on 16 vCPUs](#performance-overview) ·
[23.83× speedup on 22 TPC-H-derived queries](#performance-overview)

## Quick start

Install Docker Engine on Linux or Docker Desktop on macOS/Windows, and make
sure Docker is running. The commands below download the image from Docker Hub
and start a database with persistent storage.

### Download the image and start the database

The commands below use the `latest` tag and select `linux/amd64`; ARM hosts
require x86-64 emulation. Replace `change-me` with your own password.
The example publishes the MySQL port on the host's loopback address.
For remote connections, review the [deployment guide](https://github.com/yzsind/wodenbase/blob/main/docs/security-deployment.md)
before changing the port binding.

```bash
docker pull --platform linux/amd64 ninedata/wodenbase:latest
docker volume create wodenbase-data

docker run -d --platform linux/amd64 --name wodenbase \
  -p 127.0.0.1:8738:8738 \
  -v wodenbase-data:/var/lib/wodenbase \
  -e WB_ROOT_PASSWORD='change-me' \
  ninedata/wodenbase:latest
```

Check the container status and wait for `ready for connections` in the logs.

```bash
docker ps --filter name=wodenbase
docker logs --tail 100 wodenbase
```

### Connect to the database

Connect using the SQL client included in the container:

```bash
docker exec -it wodenbase mysql -h127.0.0.1 -P8738 -uroot -p --ssl test
```

Enter the password you set with `WB_ROOT_PASSWORD` when prompted, then verify
the connection.

```sql
SELECT 1;
```

A fresh data directory includes the `test` database and `root@localhost`.
`WB_ROOT_PASSWORD` sets the initial password only; it does not change accounts
in an existing data volume. If omitted on first start, the password is `root`.
For [offline password recovery](https://github.com/yzsind/wodenbase/blob/main/docs/password-recovery.md), stop the database container
and use the same data volume and OS UID in a separate recovery container.
TLS is advertised by default using a temporary self-signed certificate when no
certificate is configured.

### Connect from the host

Docker bridge/NAT connections do not match `root@localhost`. In the container's
SQL session, create a dedicated account for read access to `test`. Replace
the sample password and narrow the host pattern to your deployment.

```sql
CREATE USER 'app'@'%' IDENTIFIED BY 'choose-a-separate-password';
GRANT SELECT ON test.* TO 'app'@'%';
```

With a MySQL 8.0 client installed on the host:

```bash
mysql -h127.0.0.1 -P8738 -uapp -p test -e "SELECT VERSION()"
```

For remote deployments, configure a trusted TLS certificate and verify server
identity.

### Persist data and restart

```bash
docker stop wodenbase
docker start wodenbase
docker logs --tail 100 wodenbase
```

The named volume retains database files across container replacement. Reuse it
with a compatible image version to reopen the data. `docker stop` requests a
graceful shutdown through SIGTERM.

### Choose an image version

Check the [Docker Hub tags page](https://hub.docker.com/r/ninedata/wodenbase/tags)
for available tags and platforms. To select another image, use the same tag
and platform in both the `docker pull` and `docker run` commands.

Tags can change. Record `SELECT VERSION()` and inspect the pulled image's digest.

```bash
docker image inspect ninedata/wodenbase:latest --format '{{index .RepoDigests 0}}'
```

Use the returned `ninedata/wodenbase@sha256:...` reference in place of
`ninedata/wodenbase:latest` for repeatable deployments. Pulling a new image does
not update an existing container; recreate the container with the selected
image and reuse its data volume. Before changing images, check physical-format
compatibility and preserve a verified backup; see
[changing versions](https://github.com/yzsind/wodenbase/blob/main/docs/changing-versions.md).

## Highlights

- **Built for AI agents:** native vector and property graph storage and
  retrieval, SQL text generation and embeddings, with model access controls
  and execution budgets.
- **Hybrid retrieval:** SQL RRF combines two to eight independently ranked lists,
  fusing graph results through `GRAPH_TABLE`, BM25/BM25F full-text search,
  vector similarity, and scalar rankings with weights and optional score
  explanations. See the
  [graph branch guide](https://github.com/yzsind/wodenbase/blob/main/docs/hybrid-search.md#fuse-a-live-graph-branch)
  and the [complete four-branch SQL example](https://github.com/yzsind/wodenbase/blob/main/examples/graph-rag/fused.sql).
- **High-performance HTAP.** Hybrid transactional and analytical processing
  lets you run reports on the tables your application updates. A cost-based
  optimizer, parallel hash joins, vectorized execution, SIMD and automatic
  Zone Maps speed up eligible queries.
- **Native vector search:** FLOAT32, FLOAT16, BFLOAT16, INT8, and BINARY vectors;
  HNSW and IVF indexes with memory or paged storage; optional quantization; and
  exact nearest-neighbor scans. Numeric indexes support SQ8, SQ4, PQ, and BQ
  quantization.
- **Property graphs and GraphRAG:** native nodes, edges, labels, and properties;
  GQL pattern matching, bounded weighted paths, unique-key merges, and composite
  property indexes. Graph queries and updates use the same MySQL connection and
  SQL transaction. See the
  [GraphRAG guide](https://github.com/yzsind/wodenbase/blob/main/docs/graph-rag.md).
- **Online schema evolution:** build regular and unique B-tree indexes and add
  primary keys with concurrent DML. Supported column and constraint changes
  reduce query blocking; some operations still require locks.
- **Transactional storage:** heap tables, B-trees, MVCC, row locks, WAL, undo,
  crash recovery, SAVEPOINT, and XA two-phase commit.
- **SQL extensions:** DML `RETURNING`, sequences, `generate_series()`, partial
  indexes, B-tree INCLUDE, CUBE, and GROUPING SETS.
- **Operations:** online physical backup, WAL archiving, point-in-time recovery,
  direct read-only backup queries, native primary/replica replication, a recycle
  bin, and memory diagnostics.
- **Optional agent interfaces:** REST SQL and an MCP server share an optional
  HTTP listener. The [quick start](#quick-start) exposes only the MySQL protocol port.

Models run in external services, including Ollama, OpenAI Responses, and
compatible chat and embedding providers. AI functions support queries, DML, and
explicit transactions; see the
[AI guide](https://github.com/yzsind/wodenbase/blob/main/docs/ai.md) for setup,
permissions, and execution rules.

## Architecture

![wodenbase architecture: MySQL, REST SQL and MCP access; SQL/GQL with HTAP, AI, vector and graph retrieval; native storage, transactions, memory management, backups and replication](https://raw.githubusercontent.com/yzsind/wodenbase/main/assets/wodenbase-architecture.svg)

## Try graph retrieval

In the administrator session inside the container, use `test` with binary
logging disabled. Create three linked documents and follow the links up to
two hops from `intro`.

```sql
USE test;

CREATE GRAPH agent_knowledge ANY PROPERTY GRAPH;
SESSION SET GRAPH agent_knowledge;
CREATE UNIQUE GRAPH INDEX document_key
ON agent_knowledge NODE LABEL Document (key STRING);

INSERT (intro:Document {key: 'intro'}),
       (search:Document {key: 'search'}),
       (rag:Document {key: 'graphrag'}),
       (intro)-[:LINKS_TO]->(search),
       (search)-[:LINKS_TO]->(rag);

MATCH p = TRAIL (:Document {key: 'intro'})-[:LINKS_TO]->{1,2}(related:Document)
RETURN CAST(related.key AS STRING) AS document_key,
       PATH_LENGTH(p) AS hops
ORDER BY hops, document_key;

SESSION RESET GRAPH;
```

The query returns `search` (1 hop) and `graphrag` (2 hops). `GRAPH_TABLE` exposes
graph results to SQL joins and hybrid retrieval. See the
[graph query guide](https://github.com/yzsind/wodenbase/blob/main/docs/graph-queries.md)
and the [SQL vector-to-graph example](https://github.com/yzsind/wodenbase/blob/main/examples/graph-rag/table-seeds.sql).

## Try vector search

Run this in the administrator session inside the container. The example uses
sample vectors so you can try retrieval without setting up a model provider.

```sql
CREATE TABLE agent_notes (
    id BIGINT PRIMARY KEY,
    content VARCHAR(128),
    embedding VECTOR(3) NOT NULL
);

INSERT INTO agent_notes VALUES
    (1, 'order summary', STRING_TO_VECTOR('[1,0,0]')),
    (2, 'shipping details', STRING_TO_VECTOR('[1,1,0]')),
    (3, 'account settings', STRING_TO_VECTOR('[0,0,2]'))
RETURNING id;

CREATE INDEX idx_agent_notes_embedding ON agent_notes (embedding)
USING HNSW WITH (metric=l2);

SELECT id, content,
       L2_DISTANCE(embedding, STRING_TO_VECTOR('[1,0,0]')) AS distance
FROM agent_notes
ORDER BY distance
LIMIT 2;
```

The INSERT returns IDs `1`, `2` and `3`. The SELECT returns `order summary`
at L2 distance 0 and `shipping details` at distance 1. These three-dimensional vectors are illustrative; real
embedding collections must use matching model revisions and dimensions. HNSW
provides approximate nearest-neighbor search.

## Container configuration

| Setting | Behavior |
| --- | --- |
| MySQL protocol port | `8738` |
| Persistent data directory | `/var/lib/wodenbase` |
| Automatically loaded configuration | `/etc/wodenbase/wodenbase.cnf` |
| Runtime user | Non-root, UID/GID `10001:10001` |
| `WB_ROOT_PASSWORD` | Initial local administrator password on a fresh volume |
| `WB_MEMORY_TARGET` | Advisory working-set target, for example `1G`; not a hard process memory limit |
| `WB_DURABILITY` | Defaults to `strict`, synchronizing WAL before acknowledging commits |

The image includes the database server, `wodenbase-cli`, a MySQL-compatible SQL
client, `wodenbase-backup`, timezone data, and third-party license/source notices.

To supply a complete configuration file, make it readable by the container
user and mount it read-only:

```bash
cat > ./wodenbase.cnf <<'EOF'
[wodenbase]
host = 0.0.0.0
port = 8738
data_dir = /var/lib/wodenbase
durability = strict
EOF
chmod 0644 ./wodenbase.cnf

docker run -d --platform linux/amd64 --name wodenbase-custom \
  -p 127.0.0.1:8739:8738 \
  -v wodenbase-custom-data:/var/lib/wodenbase \
  -v "$(pwd)/wodenbase.cnf:/etc/wodenbase/wodenbase.cnf:ro" \
  -e WB_ROOT_PASSWORD='change-me' \
  -e WB_MEMORY_TARGET=1G \
  ninedata/wodenbase:latest
```

Keep `host = 0.0.0.0`, `port = 8738`, and `data_dir = /var/lib/wodenbase` in this
configuration to match the published port and data volume. Configuration
precedence is config file, then `WB_*` environment variables, then CLI
arguments. Arguments after the image name are passed to the server.

For supported persisted global variables, values saved by `SET PERSIST` are
loaded after these startup inputs and can override them on an existing volume;
see [configuration precedence](https://github.com/yzsind/wodenbase/blob/main/docs/configuration.md#precedence-and-when-settings-take-effect).

Bind-mounted data directories must be writable by UID/GID `10001:10001`.
On macOS Docker Desktop, use Linux named volumes for database files and backup
repositories.

## Performance overview

These native-build results compare wodenbase 1.1.0 on December 13, 2026 with
the December 1 and 7 MySQL 8.0.46 baseline. The tests measured each workload
separately. Container results depend on the image, platform and resource limits.

| Workload | wodenbase | MySQL | Advantage |
| --- | ---: | ---: | ---: |
| Point queries, 100M rows, 20 clients | 407,052 queries/s | 209,711 queries/s | **1.94x throughput** |
| Read-only transactions, 100M rows, 20 clients | 16,839 transactions/s | 7,951 transactions/s | **2.12x throughput** |
| Read-write transactions, 100M rows, 20 clients | 7,806 transactions/s | 4,780 transactions/s | **1.63x throughput** |
| TPC-C-derived New-Order, 10 warehouses, 20 terminals | 151,238.40 commits/min | 117,943.00 commits/min | **1.28x throughput** |
| TPC-H-derived analytics, SF=10, sum of 22 matching query medians | 51.031 s | 1,216.016 s | **23.83x speedup** |
| TPC-DS-derived analytics, SF=10, 85/99 verified query files | 107.243 s | 4,594.374 s | **42.84x speedup on that subset** |
| TPC-H-derived bulk import, SF=10, LOAD DATA LOCAL INFILE | 25.346 s | 370.317 s | **14.61x speedup** |

TPC-derived measurements are unaudited. Import timing excludes secondary-index
creation and `ANALYZE`. See the [detailed comparison](https://github.com/yzsind/wodenbase/blob/main/docs/performance-comparison.md)
for full results, methodology, and test conditions.

**Point-query throughput:** **1,327,407.37 queries/s**,
P95 0.55 ms, on 16 vCPUs with 100M rows and 300 remote clients in one
300-second run of the November 16, 2026 development build. See the
[sysbench report](https://github.com/yzsind/wodenbase/blob/main/docs/sysbench-100m-300clients-2026-11-16.md).

**Cohere 1M HNSW** used 16 clients on November 24, 2026. The wodenbase 1.0.3
development build, with query-candidate memoization disabled, achieved
**5,121 vs 2,142 queries/s (2.39x)** at 32 GiB and
**458 vs 139 queries/s (3.29x)** at 2 GiB, compared with PostgreSQL 18.6 and pgvector 0.8.7.
Recall@100 (wodenbase / PostgreSQL) was 94.741% / 94.395% at 32 GiB and
95.331% / 94.341% at 2 GiB. See the
[Cohere benchmark](https://github.com/yzsind/wodenbase/blob/main/docs/vector-cohere-1m-hnsw-benchmark-2026-11-24.md)
for full results and test conditions.

## MySQL compatibility

wodenbase supports a broad range of core MySQL features and SQL syntax.
Try your existing driver against the published port using the application
account above.

- **Clients and drivers:** MySQL classic protocol, prepared statements, binary
  result sets, and read-only server-side cursors support existing tools such as
  the MySQL CLI and Connector/J.
- **Core SQL:** DDL, DML, transactions, CTEs and recursive CTEs, subqueries, set
  operations, window and scalar functions, stored programs, triggers, and
  privilege management.
- **Replication:** use MySQL ROW/FULL binlogs to send or receive supported
  events. Native wodenbase standbys use WAL replication.

[Move your data logically](https://github.com/yzsind/wodenbase/blob/main/docs/mysql-migration.md)
into a fresh volume. wodenbase uses heap storage and defaults to READ COMMITTED.
REPEATABLE READ uses snapshots without InnoDB gap or next-key locks. Review the
[compatibility guide](https://github.com/yzsind/wodenbase/blob/main/docs/mysql80-compatibility.md)
for your application's SQL, locking and replication needs.

## License

wodenbase is available under the [Apache License 2.0](https://github.com/yzsind/wodenbase/blob/main/LICENSE).
