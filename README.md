<div align="center">

<img src="assets/brand/wodenbase-logo.svg" alt="wodenbase WB insight logo with an eye-shaped database cylinder" width="320" height="279">

# wodenbase

**A high-performance MySQL-compatible database for HTAP and AI agents**

Run transactions, analytics and AI retrieval on the same business data.

[Official website](https://wodenbase.com) · [English](README.md) · [简体中文](readme_cn.md)

<p>
  <a href="https://discord.gg/9GQBxkDRr" target="_blank" rel="noopener noreferrer"><img src="assets/community/discord.svg" alt="Join wodenbase on Discord" width="224" height="40"></a>
  &nbsp;
  <a href="https://docs.qq.com/doc/DZEtOQVdIVXJsVU10" target="_blank" rel="noopener noreferrer"><img src="assets/community/wechat.svg" alt="Join the wodenbase WeChat group via QR code" width="224" height="40"></a>
</p>

[Downloads and Quick Start](#quick-start) · [Why wodenbase](docs/why-wodenbase.md) · [Performance evaluation](#performance-evaluation) · [Testing](#testing) · [Built for AI Agents](#built-for-ai-agents) · [MySQL compatibility](#mysql-compatibility) · [Documentation](docs/README.md)

</div>

---

Built in Rust, wodenbase aims to be **the best replacement and upgrade for MySQL**.
wodenbase supports the MySQL classic protocol and common SQL so that **most
applications can migrate without code changes**. Keep your drivers and queries,
then add PostgreSQL-style features such as `RETURNING`, sequences and partial
indexes alongside native vector search.

| Why wodenbase | Try it |
| --- | --- |
| **MySQL compatibility** | Connect with [Java, Python, Go, C++ or Rust](examples/README.md). Use familiar tools and [ROW/FULL binlog replication](docs/mysql-migration.md) to migrate in stages. |
| **High-performance HTAP** | [Rank sales as orders arrive](#connect-and-try-sql). Parallel queries, vectorized execution and [automatic Zone Maps](docs/zone-maps.md) bring analytics to live transactional tables. |
| **Built for AI agents** | [Recommend in-stock products](docs/why-wodenbase.md#try-a-stock-aware-recommendation), combine keyword, vector and graph search in [one SQL query](examples/graph-rag/fused.sql), and connect agents through [MCP](docs/mcp.md). |

**Benchmark highlights** · [1.33 million point queries/s on 16 vCPUs](#point-query-throughput) ·
[23.83× speedup on 22 TPC-H-derived queries](#mysql-performance-comparison) ·
[2.39× pgvector throughput at 32 GiB](#vector-retrieval)

**[Download wodenbase 1.1.5](#quick-start)** · Released December 24, 2026 ·
[Release notes and upgrade checks](docs/release-notes-1.1.5.md) ·
[Docker](#docker) · [Build from source](#build-from-source)

## Quick Start

Download [wodenbase 1.1.5](https://github.com/yzsind/wodenbase/releases/tag/v1.1.5).
Packages include `wodenbase`, `wodenbase-cli`, `wodenbase-backup` and license
materials. Linux packages include the systemd installer. Windows packages include
the native service installer. Verify downloads with `SHA256SUMS`.

GitHub and the China download acceleration links provide identical files.

| Platform | GitHub | China download acceleration |
| --- | --- | --- |
| macOS Apple Silicon | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-macos-arm64.tar.gz) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-macos-arm64.tar.gz) |
| Linux x86_64 (glibc 2.17+) | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-linux-x86_64.tar.gz) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-linux-x86_64.tar.gz) |
| Linux ARM64 (glibc 2.17+) | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-linux-arm64.tar.gz) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-linux-arm64.tar.gz) |
| Windows x64 | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-windows-x86_64.zip) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-windows-x86_64.zip) |
| Build information | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-build-info.json) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-build-info.json) |
| SHA-256 checksums | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/SHA256SUMS) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/SHA256SUMS) |

### Run a downloaded binary

Extract a release package and open a terminal in the directory containing the
executable. On macOS or Linux, start it with:

```bash
./wodenbase --data-dir ./data --port 8738
```

On Windows, run the equivalent command in PowerShell:

```powershell
.\wodenbase.exe --data-dir ./data --port 8738
```

By default, wodenbase listens on `0.0.0.0:8738` (all IPv4 interfaces).
These commands store data in `./data`. Leave this terminal open.

### Connect and try SQL

In a second terminal, open the extracted directory and run the included client
on macOS or Linux.

```bash
./wodenbase-cli --no-config -h127.0.0.1 -P8738 -uroot -p test
```

On Windows, use PowerShell.

```powershell
.\wodenbase-cli.exe --no-config -h127.0.0.1 -P8738 -uroot -p test
```

If you already have a MySQL 8.0 client, you can also connect with this command.

```bash
mysql -h127.0.0.1 -P8738 -uroot -p test
```

A fresh data directory includes the `test` database and a loopback-only
`root@localhost` account. At the prompt, enter `root` unless you set
`WB_ROOT_PASSWORD` before first startup. This setting leaves existing accounts
unchanged. See [password recovery](docs/password-recovery.md) for a lost password
and [security deployment](docs/security-deployment.md) before allowing remote access.

In a fresh `test` database, record three orders and rank regions by revenue.

```sql
CREATE TABLE orders (
    id BIGINT PRIMARY KEY,
    region VARCHAR(32),
    amount DECIMAL(12, 2)
);

INSERT INTO orders VALUES
    (1, 'east', 120.00),
    (2, 'south', 80.00),
    (3, 'east', 180.00)
RETURNING id;

SELECT region,
       SUM(amount) AS revenue,
       DENSE_RANK() OVER (ORDER BY SUM(amount) DESC) AS revenue_rank
FROM orders
GROUP BY region
ORDER BY revenue_rank, region;
```

`RETURNING` gives you the three inserted IDs in the same round trip.
The report reads those orders directly.

| region | revenue | revenue_rank |
| --- | ---: | ---: |
| east | 300.00 | 1 |
| south | 80.00 | 2 |

Next, [try vector search](#try-vector-retrieval-and-returning) without a model
service or [run an application example](examples/README.md). To stop the local
server, exit the client and press Ctrl+C in the server terminal.

### Build from source

Install Rust through rustup, a native C/C++ toolchain, Perl, and a MySQL 8.0
client. Cargo uses the repository's pinned Rust 1.95.0 toolchain from
`rust-toolchain.toml`; the shell commands below target macOS and Linux. See
[build requirements](docs/hardware-and-os-requirements.md#build-toolchain-building-from-source)
for platform details.

```bash
git clone --branch v1.1.5 https://github.com/yzsind/wodenbase.git wodenbase
cd wodenbase
cargo build --release --locked --bin wodenbase

WB_DATA_DIR=/tmp/wodenbase/data \
  ./target/release/wodenbase --port 8738
```

Use the [MySQL client command](#connect-and-try-sql) in a second terminal.
To create a local release package, run `scripts/package_release.py`.

### Windows service

In the extracted directory, open an elevated 64-bit Windows PowerShell
session and install the native service.

```powershell
.\install-windows-service.ps1
```

The installer creates a virtual service account and a new data directory.
Review the private configuration and initial password, then run
`Start-Service wodenbase`. See the
[Windows service guide](docs/windows-service.md) for the initial password,
boot startup, custom instances, shutdown and uninstall.

### Linux systemd service

Linux release packages include a Bash installer for running the downloaded binary
as a service, without a Rust toolchain:

```bash
sudo bash ./install-systemd.sh
```

It creates a dedicated service account, a private configuration with a random
initial root password, and the service unit. Start the service manually with
`sudo systemctl start wodenbase`; optionally enable startup at boot with
`sudo systemctl enable wodenbase`. See the
[systemd installation guide](docs/systemd.md) for source builds, earlier packages,
existing data, installation paths, and service management.

Uninstall with `sudo bash ./install-systemd.sh --uninstall`; configuration,
database files, and the service account are preserved for a later reinstall.

### Docker

With Docker running, pull the published image from
[Docker Hub](https://hub.docker.com/r/ninedata/wodenbase) and start the database.
These commands select `linux/amd64`; ARM hosts require x86-64 emulation.
Replace `change-me` with your own password and ensure port `8738` is available.

```bash
docker pull --platform linux/amd64 ninedata/wodenbase:latest
docker volume create wodenbase-data

docker run -d --platform linux/amd64 --name wodenbase \
  -p 127.0.0.1:8738:8738 \
  -v wodenbase-data:/var/lib/wodenbase \
  -e WB_ROOT_PASSWORD='change-me' \
  ninedata/wodenbase:latest

docker exec -it wodenbase mysql -h127.0.0.1 -P8738 -uroot -p --ssl test
```

Enter the password set with `WB_ROOT_PASSWORD` on a fresh volume. Use `docker stop wodenbase`
to stop and `docker start wodenbase` to restart; the named volume retains the data.
Bridge/NAT connections through the published port do not match `root@localhost` —
create a dedicated account in that SQL session for host connections. The image
includes TLS, `fast-alloc` and the MySQL replication receiver. Configure a
replication channel to start receiving changes.
See the [Docker deployment guide](docs/docker.md) for certificates, mounted
configuration and connecting from the host, and the
[Docker Hub quick start](docs/dockerhub.md#choose-an-image-version) for choosing
an image tag and platform.

### Platforms and distribution

Prebuilt archives cover macOS Apple Silicon, Linux x86_64, Linux ARM64 and
Windows x64. Native source builds also support Intel Macs. Windows foreground
operation on local NTFS has been verified on Windows 11 and Windows Server
2022. See [hardware and OS requirements](docs/hardware-and-os-requirements.md)
for runtime dependencies, CPU requirements and platform verification details.

## Architecture

![wodenbase architecture: MySQL, REST SQL and MCP access; SQL/GQL with HTAP, AI, vector and graph retrieval; native storage, transactions, memory management, backups and replication](assets/wodenbase-architecture.svg)

## REST SQL and MCP

The optional [REST SQL API](docs/rest-api.md) provides parameterized SQL and
NDJSON streaming. The [MCP Server](docs/mcp.md) adds tools for database and table
discovery, schema and plan inspection, SQL execution, and session management.

Both interfaces share an HTTP listener and MySQL accounts and permissions.
They support batching, transactions through persistent sessions, timeouts,
and cancellation. API keys inherit the owner's current privileges and quotas
and are managed over a TLS-authenticated MySQL connection. Enable the endpoints
explicitly; HTTPS is the default.

## Built for AI Agents

An agent's data needs change with every task: add a column, build an index,
write embeddings, store entity relationships, then join retrieval results back
to business data. wodenbase combines transactional data, native vector and
property graph storage and retrieval, and SQL access to external models for
retrieval-augmented generation (RAG), GraphRAG, knowledge bases, and persistent
agent memory.

### Model calls in SQL: generate text and embeddings

- **Text generation**: `AI_GENERATE` accepts a prompt or text message history for summarization, classification, extraction, and answer generation over selected data.
- **Native embeddings**: `AI_EMBED` returns a FLOAT32 `VECTOR` with validated dimensions. Text and explicit image URL/BLOB inputs are supported through configured adapters; `AI_EMBED_DETAIL` also accepts batches of texts or image URLs.
- **Local and remote services**: configure SQL connection and model objects for Ollama, OpenAI Responses, Chat Completions-compatible services, Embeddings-compatible services, DashScope multimodal embeddings, and vLLM Chat Embeddings. Model weights and inference run outside wodenbase.
- **Structured results**: generation can request JSON Schema output when the configured deployment supports it; wodenbase parses and validates the result locally. `_DETAIL` functions expose model revision, provider-reported token usage, timings, and explicit call errors.

AI functions work in queries, variable assignments, DML, and explicit
transactions. For eligible autocommit queries with AI only in the final
projection, filtering, joins, sorting and `LIMIT` select rows before model calls.
Calls in filters or sorting can process rows outside the final result. See
[LLM and embedding calls](docs/ai.md) and the
[AI function reference](docs/function/ai/README.md) for setup and supported SQL contexts.

### Online DDL: schemas that evolve with the task

wodenbase's heap tables keep row storage separate from indexes, so adding a primary
key does not reorganize the heap into a clustered table. Schema versions,
online builds, and concurrent change capture reduce interruption during
supported schema changes:

- **Online index and primary key creation**: regular and unique B-tree indexes and newly added primary keys allow concurrent DML while being built.
- **Read-compatible column changes**: adding columns without storage rewrites, compatible type modifications, and some metadata-only changes keep ordinary queries running.
- **Online column type changes**: supported physical rewrites use shadow storage and incremental catch-up, allowing concurrent reads and writes during the build.
- **Constraints and charset settings**: online foreign keys, CHECK constraints, and default charset/collation metadata changes.

Preparation and publication still require barriers, and some physical rewrites
and partition operations wait for readers. Supported algorithms and lock modes
depend on the operation, types, and indexes. See
[ALTER TABLE](docs/statement/ddl/alter-table.md),
[online column type changes](docs/online-column-type-change.md), and the
[DDL compatibility boundaries](docs/mysql80-compatibility.md#table-ddl).

### Native property graphs: data and retrieval for GraphRAG

wodenbase natively stores nodes, edges, labels, and properties. Use GQL pattern
matching, graph updates, and bounded path traversal through the same MySQL
connection. Property indexes, unique-key merges, and paths ranked by hops or
weights support knowledge graphs, entity relationships, and GraphRAG.
`GRAPH_TABLE` brings graph results into SQL joins and hybrid retrieval; vector
search, graph expansion, and document lookups can share one SQL transaction.

In a `test` database session with binlogging disabled, create three linked
documents and retrieve up to two hops from `intro`:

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

The query returns `search` (1 hop) and `graphrag` (2 hops). See the
[property graph and GraphRAG guide](docs/graph-rag.md) and
[graph query guide](docs/graph-queries.md) for syntax and operations. The
[single-statement example](examples/graph-rag/table-seeds.sql) combines SQL
vector retrieval with graph traversal.

### Native vectors: from storage to large-scale similarity search

- **Native `VECTOR(n, datatype)` type**: FLOAT32 (default), FLOAT16, BFLOAT16, INT8, and BINARY retain their native payloads. Numeric vectors support L2, cosine, and dot-product distance; BINARY supports Hamming and Jaccard. Dimension limits depend on the datatype, from 16,383 for FLOAT32 to 524,256 bits for BINARY.
- **HNSW and IVF indexes**: both support memory and paged storage. Paged index pages participate in the buffer pool and WAL, allowing index payloads to exceed memory capacity; exact KNN scans are also available.
- **Explicit quantization**: `WITH (quantization=sq8|sq4|pq|bq)` compresses numeric index payloads, with final re-ranking against visible heap values. The default is `none`; search breadth and re-ranking budgets determine the recall, memory, and latency tradeoff.
- **Unified SQL**: the optimizer recognizes `ORDER BY distance LIMIT k` and supports parameterized queries; vector writes participate in transaction commit and rollback.

Combined with JSONB, full-text, and structured queries, this supports semantic search, knowledge retrieval, and agent memory. Start with the [vector data and similarity search guide](docs/vector-search.md), then see [vector datatypes and indexes](docs/vector-indexes.md) for HNSW/IVF storage options, training, limits, and recovery, and the [vector function reference](docs/function/vector/README.md).

### Hybrid retrieval: graph, full-text, vector, and scalar search

wodenbase combines [BM25 and BM25F full-text search](docs/fulltext-search.md),
boolean search, query expansion, and word, `ngram`, `mixed`, and `jieba` Chinese tokenization with
native vector retrieval. Token inspection, score explanations and highlighting
help tune keyword relevance. The SQL `RRF` expression
fuses two to eight independently ranked lists using reciprocal rank fusion,
combining graph retrieval through `GRAPH_TABLE`, full-text search, vector
similarity, and scalar rankings in one SQL statement, with configurable weights
and optional per-branch score explanations. Its results can feed ordinary joins,
CTEs, aggregation, and window functions. See the
[graph branch guide](docs/hybrid-search.md#fuse-a-live-graph-branch) and the
[complete four-branch SQL example](examples/graph-rag/fused.sql).

Applications can apply tenant, authorization, deletion, and model-version
filters inside each retrieval branch before its candidate limit, then join the
fused IDs back to source text and business records. All branches share the
statement's transaction view. The [hybrid search guide](docs/hybrid-search.md)
includes Python retrieval examples, optional external reranking, and a
[LangChain adapter](examples/python/hybrid_langchain.py). Retrieval quality
depends on the data, models, and candidate windows.

### Governed model access and observable calls

- **Model privileges**: `AI_ADMIN` manages AI objects; `AI_USE` can be granted per model independently of table read privileges.
- **Encrypted credentials**: API keys are stored as encrypted Secrets. SQL metadata views do not expose decrypted keys; Secret DDL requires TLS.
- **Bounded execution**: concurrency, queue, memory, request-rate, and output budgets govern model calls. Deadlines and `KILL` cancel local waits, and optional node policies restrict outbound destinations.
- **Visibility**: `SHOW AI MODELS` and `information_schema.WB_AI_RUNTIME_STATUS` expose configuration and runtime state. `EXPLAIN` shows the external stage without calling a provider; `EXPLAIN ANALYZE` executes it.

Database rollback or cancellation cannot undo requests already received by an
external provider. See the [administration guide](docs/ai.md#administration-and-visibility).

### Try vector retrieval and RETURNING

Still in the `test` database, create a small collection on a `VECTOR` column
declared `NOT NULL`; `RETURNING` gives the inserted IDs directly to the caller:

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

The INSERT returns IDs `1`, `2` and `3`. The query finds `order summary` at L2
distance 0 and `shipping details` at distance 1. HNSW provides approximate
nearest-neighbor search. Recall and performance on larger collections depend
on data and parameters. See
[CREATE INDEX](docs/statement/ddl/create-index.md),
[vector functions](docs/function/vector/README.md), and
[INSERT RETURNING](docs/statement/dml/insert.md).

### Try model calls

After configuring and authorizing `test.local_chat` and `test.local_embed`
with the [Ollama setup](docs/ai.md#configure-ollama), try model calls through the
same SQL connection:

```sql
SELECT AI_GENERATE('test.local_chat',
                   'Explain how semantic search helps an AI agent.') AS answer;

SET @query_embedding = AI_EMBED('test.local_embed', 'shipping details');
SELECT VECTOR_DIM(@query_embedding) AS embedding_dimensions;
```

Use that query embedding to search a collection populated with the same model
revision and vector dimensions. The three-dimensional vectors in `agent_notes`
above are illustrative values and do not share the configured model's embedding space.

## High-performance HTAP

Hybrid transactional and analytical processing (HTAP) lets you run reports
on the tables your application updates. For example, a sales dashboard can
[rank regional revenue](#connect-and-try-sql) as orders arrive, without waiting
for a separate data export.

| Design | Capability |
| --- | --- |
| **Transactional storage** | Heap tables, B-trees, MVCC, row locks, WAL, undo, and crash recovery, with SAVEPOINT and XA two-phase commit. |
| **Cost-based optimizer** | Uses statistics and a cost model for access paths, join orders, and join algorithms; decorrelates eligible subqueries. |
| **Parallel hash join** | Uses multiple cores for joins, scans, and aggregation on complex analytical SQL. |
| **Vectorized execution and SIMD** | Processes data in batches, cutting per-row dispatch and computation overhead on suitable paths. |
| **Automatic scan reduction** | Combines zone maps, partition pruning, predicate pushdown, projection pruning, and covering indexes. |
| **Unified memory management** | Coordinates the buffer pool, caches, and executor budgets; sort and hash-join operators spill to disk. |

`SHOW WB MEMORY`, `SHOW WB MEMORY SESSIONS`, and `SHOW ENGINE WB STATUS`
expose memory and engine diagnostics. See [optimizer and operators](docs/optimizer-and-operators.md),
[MVCC and locking](docs/mvcc-and-locking.md), and
[memory configuration](docs/configuration-resources.md) for execution paths,
concurrency, and resource budgets.

## MySQL compatibility

wodenbase covers a broad range of core MySQL features and SQL syntax.
Use the MySQL CLI, Connector/J or another [classic-protocol driver](examples/README.md).
wodenbase supports prepared statements, binary results and read-only server-side
cursors, along with common DDL, DML, CTEs, window functions, routines and triggers.

Before moving an application, check three areas.

- **Data transfer.** Import schema and rows logically into a fresh wodenbase
  directory. wodenbase stores rows in heap tables with separate indexes.
  InnoDB data files require their original engine.
- **Transactions.** The default is `READ COMMITTED`. `REPEATABLE READ` uses
  snapshots without InnoDB gap or next-key locks. Test concurrent inserts if
  application logic relies on locking a range.
- **Replication.** MySQL binlog integration supports source and receiver roles
  with `ROW` format and `FULL` row images. Use [parallel apply](docs/configuration.md#parallel-mysql-replication)
  to replay independent transactions or [native WAL replication](docs/native-replication.md)
  for a physical wodenbase standby.

See the [MySQL 8.0 compatibility matrix](docs/mysql80-compatibility.md) for
supported SQL and protocols and the [migration guide](docs/mysql-migration.md)
for validation, cutover and rollback.

## Practical extensions beyond MySQL

| Feature | Use |
| --- | --- |
| **FULL OUTER JOIN** | Compare datasets while retaining unmatched rows from both sides. |
| **CUBE / GROUPING SETS** | Compute several levels of aggregation in one query. |
| **Window GROUPS / EXCLUDE** | Express additional window frame and exclusion rules. |
| **Wider TIMESTAMP range** | Supports dates beyond 2038, up to year 9999. |
| **Sequences** | Allocate identifiers independently of a table with `NEXTVAL` and read the session value with `CURRVAL`. |
| **DML `RETURNING` with OLD / NEW** | Return modified rows directly, saving follow-up queries; multi-target restrictions apply. |
| **`generate_series()`** | Integer, decimal, and datetime series for time axes, gap filling, and data generation. |
| **TABLESAMPLE** | Explore data with row/page sampling, percentage or exact row counts, and repeatable samples. |
| **B-tree INCLUDE** | Cover query columns without adding them to the search key. |
| **Partial indexes** | Index only rows satisfying a WHERE predicate, including conditional uniqueness and supported retrieval indexes. |
| **`CREATE OR REPLACE` routines** | Replace procedure and function definitions while preserving routine grants. |
| **SQL ROWID** | Locate heap rows directly; physical addresses can be reused. |

See the [SQL capability map](docs/mysql80-compatibility.md#select-capabilities),
[DML RETURNING](docs/dml-returning.md), [sequences](docs/sequences.md),
[series generation](docs/generate-series.md), and [SQL ROWID](docs/rowid.md).

## Data protection and native replication

wodenbase combines recovery with direct SQL inspection, giving operators and agents
more ways to investigate earlier data before restoring an entire instance.

| Capability | What it gives you |
| --- | --- |
| [Recycle bin](docs/recycle-bin.md) | Query and restore retained tables after eligible DROP or TRUNCATE operations, including tables removed by DROP DATABASE. |
| [Time travel](docs/mysql80-compatibility.md#time-travel-queries) | Query and join historical data with `FOR SYSTEM_TIME AS OF` within the retained history window. |
| [Direct backup queries](docs/backup-and-recovery.md) | Open a sealed physical base read-only without copying the whole database or replaying WAL. |
| [Online backup and PITR](docs/backup-and-recovery.md) | Capture a full instance baseline, archive subsequent WAL, verify recovery inputs, and restore by time or LSN. |
| [Native WAL replication](docs/native-replication.md) | Maintain a wodenbase standby independently of MySQL binlog, with asynchronous or semi-synchronous replication and controlled role changes. |

The recycle bin defaults to a seven-day retention target, subject to expiration
and disk-pressure reclamation; triggers, foreign keys, row policies, and grants
are not restored with the table. WAL archiving is enabled separately from a full
backup. Native role changes require external fencing of the former primary.

## Performance evaluation

### Point-query throughput

The November 16, 2026 development build exceeded **1 million QPS on 16 vCPUs**
in a sysbench point-select test.

| Workload | wodenbase QPS | P95 latency |
| --- | ---: | ---: |
| `oltp_point_select` | **1,327,407.37** | **0.55 ms** |

The test used 100M rows across 10 tables and 300 remote client threads in one 300-second run.
See the [sysbench report](docs/sysbench-100m-300clients-2026-11-16.md)
for full results and test conditions.

### Smart indexing: fewer full scans without manual indexes

Automatic **Zone Maps**, enabled by default on persistent user tables, use
per-block summaries to skip data that cannot match a filter, reducing scans
without a manual index for every query pattern. Missing or untrusted summaries
fall back to ordinary scans.

With **15 million TPC-H SF=10 orders** and no user-created indexes,
wodenbase 1.0.3 and MySQL 8.0.46 produced these lookup times.

| Lookup | wodenbase median (ms) | MySQL median (ms) | Speedup |
| --- | ---: | ---: | ---: |
| Order ID (ordered column) | **1.206** | 7,577.824 | **6,281.8x** |
| Customer ID (scattered column) | **32.466** | 7,678.232 | **236.5x** |

Single-threaded, warm-cache medians. See the
[no-index lookup benchmark](docs/zone-map-no-index-benchmark.md) for full results
and test conditions.

For the ordered lookup, [Zone Maps](docs/zone-maps.md) narrowed the scan to
64 of 136,996 heap pages. Data layout, selectivity and execution speed all
contributed to the measured differences.

### MySQL performance comparison

The comparison uses wodenbase **1.1.0** measurements from December 13, 2026
and MySQL **8.0.46** results from December 1 and 7. Each workload ran separately.

| Workload | wodenbase | MySQL | Throughput ratio or speedup |
| --- | --- | --- | --- |
| Point queries · 100M rows, 20 clients | 407,052 queries/s | 209,711 queries/s | **1.94x throughput** |
| Read-only transactions · 100M rows, 20 clients | 16,839 transactions/s | 7,951 transactions/s | **2.12x throughput** |
| Read-write transactions · 100M rows, 20 clients | 7,806 transactions/s | 4,780 transactions/s | **1.63x throughput** |
| TPC-C-derived New-Order · 10 warehouses, 20 terminals | 151,238.40 commits/min | 117,943.00 commits/min | **1.28x throughput** |
| TPC-H-derived analytics · SF=10, sum of 22 verified query medians | 51.031 s | 1,216.016 s | **23.83x speedup** |
| TPC-DS-derived analytics · SF=10, 85/99 verified query files | 107.243 s | 4,594.374 s | **42.84x speedup on that subset** |
| Bulk import · TPC-H SF=10, `LOAD DATA LOCAL INFILE` | 25.346 s | 370.317 s | **14.61x speedup** |

TPC-derived measurements are unaudited. Import timing covers loading and
durable commits, with secondary indexes and `ANALYZE` completed afterward.
See the [detailed comparison](docs/performance-comparison.md) for full results,
methodology, and test conditions.

### Vector retrieval

**Cohere 1M HNSW** compared a wodenbase 1.0.3 development build with PostgreSQL
18.6 and pgvector 0.8.7 on November 24, 2026. Both used 16 clients and the same
search settings for 768-dimensional FLOAT32 cosine Top-100 retrieval.
wodenbase query-candidate memoization was disabled.

| Database memory limit | wodenbase | PostgreSQL + pgvector | Throughput ratio |
| --- | ---: | ---: | ---: |
| 32 GiB | 5,121 queries/s | 2,142 queries/s | **2.39x** |
| 2 GiB | 458 queries/s | 139 queries/s | **3.29x** |

Same 16-vCPU host, durable commits. Recall@100 (wodenbase / PostgreSQL):
94.741% / 94.395% at 32 GiB; 95.331% / 94.341% at 2 GiB.
See the [Cohere 1M benchmark](docs/vector-cohere-1m-hnsw-benchmark-2026-11-24.md)
for full results and test conditions.

## Testing

The [November 17, 2026 CI runs](tests/fuzz/README.md#published-ci-snapshot)
at `1316cbf4` recorded **over 12,000 passing regression tests and one million
fuzz input executions**.

| Test area | Verified scope and results | Evidence |
| --- | --- | --- |
| Automated regressions | **12,077 passed** across three test partitions. | [CI](https://github.com/yzsind/wodenbase/actions/runs/44028187611) |
| SQL functions | **450 function names**, including aliases, have associated tests; 430 names have **1,294 fixture cases**, with dedicated integration tests for the other 20. | [CI](https://github.com/yzsind/wodenbase/actions/runs/44028187611) |
| Fuzz testing with AddressSanitizer | **1,065,432 input executions; 14/14 selected targets passed**, out of 15 declared targets. Covers protocol decoding, storage, SQL parsing and expression execution. | [Safety CI and artifacts](https://github.com/yzsind/wodenbase/actions/runs/44028187290) |
| Concurrency and fault recovery | **4 Jepsen workloads, 8 crash/COMMIT-disconnect recovery cases and 16 I/O fault combinations passed**, alongside native replication and semi-sync checks. | [Safety CI](https://github.com/yzsind/wodenbase/actions/runs/44028187290) |

Fault tests check that acknowledged commits survive, unfinished transactions
leave no partial writes, and recovery preserves consistent data. They use local
processes and injected network or I/O faults. See the [Jepsen](tests/jepsen/README.md)
and [fuzz](tests/fuzz/README.md) guides for scope and reproduction.

Counts describe the cited runs: function cases are included in the regression
suite, and fuzz counts measure input executions. See the
[test scope and historical CI records](tests/fuzz/README.md#published-ci-snapshot)
for coverage boundaries, the excluded differential target, and its separate run.

## Documentation

Use [current source changes](docs/current-source.md) and
[changing versions](docs/changing-versions.md) for source builds and
existing-data upgrades. For downloaded releases, use documentation from the
matching Git tag.

| Entry point | Contents |
| --- | --- |
| [Why wodenbase](docs/why-wodenbase.md) | HTAP mixed workloads, AI capabilities, application benefits, and performance evidence |
| [Documentation index](docs/README.md) | Product, SQL, operations, and implementation docs |
| [Feature overview](docs/feature-overview.md) | Capability map and implementation boundaries |
| [AI model calls](docs/ai.md) / [Hybrid search](docs/hybrid-search.md) | Model setup, embeddings, generation, permissions, and retrieval fusion |
| [SQL statements](docs/statement/README.md) / [Functions](docs/function/README.md) | Syntax, semantics, and usage examples |
| [Partial indexes](docs/partial-indexes.md) / [Zone Maps](docs/zone-maps.md) | Predicate-qualified indexes and automatic scan pruning |
| [Time travel](docs/time-travel.md) | Historical reads, retention, and schema boundaries |
| [Configuration guide](docs/configuration.md) / [Config template](wodenbase.cnf.example) | Startup options, environment variables, and runtime settings |
| [Data directory and recovery](docs/storage-format.md) | File roles, format compatibility, durability, and crash recovery |

See the [client manual](docs/wodenbase-cli.md) for scripts, output formats and TLS.

## Reporting issues

Submit bug reports through [GitHub Issues](https://github.com/yzsind/wodenbase/issues).
Follow the [issue reporting guide](docs/reporting-issues.md) and include the exact
wodenbase version, operating system, relevant logs, and reproducible steps and scripts.

wodenbase is licensed under the [Apache License 2.0](LICENSE).

Friend link: [LINUX DO Community](https://linux.do/). Thank you to the community for providing a space for discussion and feedback.
