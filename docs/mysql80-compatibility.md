# wodenbase vs MySQL 8.0.46 Feature and Compatibility Comparison

wodenbase supports the MySQL classic protocol, common SQL and ROW/FULL binlog
integration. This reference compares observable behavior against **MySQL
Community Server 8.0.46**.

| For your application | Start here |
| --- | --- |
| Reuse a driver or connection pool | [Client examples](../examples/README.md) · [Protocol and authentication](#1-client-protocol-and-connections) |
| Bring a schema and existing queries | [Table DDL](#table-ddl) · [Data types](#data-types) · [DML](#3-data-manipulation-language-dml) · [SELECT](#select-capabilities) |
| Check concurrent writes | [Transaction isolation](#isolation-levels-and-transactions) · [Locking reads](mvcc-and-locking.md#locking-reads-wait-strategies-and-deadlocks) |
| Replicate changes and switch applications | [Replication](#10-replication) · [Migration guide](mysql-migration.md) |
| Explore additional SQL features | [Feature overview](feature-overview.md) · [Practical extensions](../README.md#practical-extensions-beyond-mysql) |

The comparison baseline is documented in the
[MySQL 8.0 Reference Manual](https://dev.mysql.com/doc/refman/8.0/en/) and
[MySQL 8.0.46 Release Notes](https://dev.mysql.com/doc/relnotes/mysql/8.0/en/news-8-0-46.html).

## Conventions in This Document

wodenbase describes each capability's supported behavior, differences from
MySQL, and physical effects with the following markers:

| Marker | Meaning |
|---|---|
| **✅ Compatible** | The main observable semantics align with MySQL 8.0.46 within the documented scope |
| **◑ Partially compatible** | Core capabilities work, but semantic, scope, performance, or operational differences explicitly listed in this document exist |
| **△ Metadata compatible** | Parsed, persisted, or echoed for migration/tool compatibility without the corresponding physical effect. The compatibility contract requires a warning. The replication section lists current exceptions. |
| **➕ wodenbase extension** | Capabilities offered by wodenbase in addition to what MySQL 8.0.46 provides |
| **❌ Not supported** | Returns a clear error (usually 1235/1064/1231); never a silent no-op |

> Compatibility markers apply to the forms and runtime data sources documented
> in each section. They describe behavior, not official MySQL test-suite
> certification. Unsupported SQL and protocols return explicit errors;
> metadata options and hints follow their documented diagnostic rules.

Errors and diagnostics use **MySQL 8.0.46** as the fixed baseline. See
[Error Codes and Diagnostics](error-codes.md) for the complete
errno/symbol/SQLSTATE catalog, the WB reserved ranges, `SIGNAL/RESIGNAL`
rules, and the catalog refresh process.

The wodenbase database core is implemented in Rust (2021 edition, `tokio`).
It combines MySQL client and common SQL compatibility with native storage,
locking, and operations. The sections below identify the supported interfaces
and differences from InnoDB and the MySQL ecosystem.

### Overall Conclusions

| Area | Compatibility Level | Key Conclusion |
| --- | --- | --- |
| Classic protocol, TLS, authentication | ✅/◑ | Common MySQL CLI/JDBC paths work; no X Protocol |
| Common DDL/DML/SELECT | ✅/◑ | Common paths work; composite ALTER, view DML, and locking reads have shape restrictions |
| Data types, functions, character sets | ✅/◑ | Mainstream types and functions are supported. Check [spatial operations](function/spatial/README.md) and [conversion rules](data-types.md) for specific cases |
| InnoDB physical/locking semantics | ◑ | Native ACID engine, incompatible with the InnoDB file format; RR is snapshot isolation |
| Optimizer and executor | ➕/◑ | CBO, parallelism, vectorization, and spilling implemented; coverage depends on operators and expressions, and plans are not guaranteed to match MySQL |
| System schemas and SHOW | ◑ | [System schemas](system-metadata-coverage.md) expose live diagnostics, catalog data and compatibility-only tables |
| MySQL replication | ◑ | ROW/FULL source-replica pipeline works; optional parallel row apply, no SBR/MIXED or MINIMAL |
| MySQL operations ecosystem | ◑/❌ | Common configuration/logging/privilege surfaces work; no Group Replication, Router, Shell/X, or plugin ABI |
| wodenbase extensions | ➕ | VECTOR/HNSW/IVF, Zone Map, time travel, sequences, DML RETURNING, physical replication, and more |

**➕ Table sampling:** `TABLESAMPLE` supports row/page sampling by percentage or exact row count, execution-time parameters, `REPEATABLE`, and parallel scans over user base tables and partitions. The default is `SYSTEM` percentage sampling. MySQL 8.0.46 has no equivalent TABLESAMPLE clause; see [SELECT table sampling](statement/query/select.md#table-sampling) for semantics and restrictions.

### Intentional SQL Differences

The following behaviors are intentional and should be considered when comparing
results or affected-row counts with MySQL:

- `INSERT(str, pos, len, replacement)` counts Unicode characters consistently,
  including supplementary characters. It does not reproduce MySQL's observed
  byte-position boundary behavior for multibyte strings.
- Generated columns may depend on `AUTO_INCREMENT` columns. Assigning
  `DEFAULT(generated_column)` recomputes the generated value, and successive
  BEFORE triggers observe generated values recomputed from the latest NEW row.
  Column-referencing default expressions are evaluated even when BEFORE
  triggers exist.
- [FULLTEXT stopword comparisons](fulltext-search.md#search-modes) preserve
  case under case-sensitive and binary collations. Under `utf8mb4_0900_ai_ci`,
  `thé` matches the built-in stopword `the`.
- Computed numeric result types and display lengths follow wodenbase's resolved
  expression domains; they need not match MySQL's internal display-width
  estimates byte for byte.

- Mixed integer/DECIMAL `CASE` and `IF` results retain the common DECIMAL scale,
  consistent with their result metadata; a selected integer branch can display
  as `128.0`.
- Nonrecursive CTEs can reference a CTE defined later in the same `WITH` clause.
  Window position functions return signed integers, so subtracting two
  `ROW_NUMBER()` results can produce a negative number.
- Valid year-0000 dates use the proleptic Gregorian calendar for date arithmetic;
  boundary behavior can differ from MySQL. `FROM_DAYS` separately maps day
  numbers at or below 365 to the zero date, so it is not a year-0000 inverse
  of `TO_DAYS`. See [temporal rules](function/date-time/README.md#temporal-inputs-and-precision).
- `REPLACE` counts the actual deleted and inserted rows. Replacing one
  conflicting row reports two affected rows even when its values are unchanged.
- Mixed explicit/generated `AUTO_INCREMENT` inserts allocate generated values
  as needed; they do not discard MySQL-style unused batch reservations.
- When several columns in one strict INSERT are invalid, the first reported
  error can differ because expressions are evaluated before row coercion. The
  rejected statement remains atomic.
- Scalar operand evaluation is not suppressed just because a comparison has
  a NULL operand, or because IS NULL/COUNT can sometimes infer non-nullability.
  Invalid JSON paths and arithmetic overflow still raise their normal errors.
  Use CASE to guard computations that must not execute.
- Date-only TIMEDIFF operands denote midnight on their calendar dates:
  `TIMEDIFF('2024-01-01','2023-12-31')` returns `24:00:00`.
- Unicode comparisons may promote utf8mb3 text and utf8mb4 literals to a common
  Unicode domain instead of rejecting a supplementary character literal with
  MySQL error 1267. Persisting four-byte characters in an utf8mb3 column remains
  invalid. Regular expressions consistently reject mixed binary/text operands
  with error 3995, including when a numeric subject is converted to text.
- Error locations and explanatory messages need not use MySQL's exact English
  wording. Most JSON argument-type errors use the JSON error family.
  JSON_UNQUOTE reports 3064 for a non-string SQL scalar. Strict writes
  of non-finite DOUBLE strings use error 1367. These are explicit rejections.
- For very large finite DOUBLE values, `ROUND`/`TRUNCATE` preserve the input
  when the requested decimal positions are below its numeric resolution;
  `FORMAT` renders that finite result instead of an intermediate-overflow zero.

---

## 1. Client Protocol and Connections

**✅/◑ Core paths of the MySQL classic protocol v10.**

### Authentication Plugins

| Plugin | Status | Notes |
|---|---|---|
| `caching_sha2_password` | ✅ | Default plugin. Persistent credentials use the MySQL `$A$005$` + 20-byte salt + SHA-256 crypt 5000 rounds format; after a successful full authentication, stage2 is cached and subsequent connections take the nonce-bound fast authentication path; RSA/TLS full auth supported |
| `mysql_native_password` | ✅ | Classic scramble path |
| `sha256_password` | ✅ | RSA public key exchange when not using TLS |

- The `default_auth_plugin` startup setting controls the plugin advertised during the handshake and the default for new accounts. The read-only `default_authentication_plugin` variable reports this setting. Existing accounts keep their own plugins.
- **TLS / mTLS**: advertised by default; `REQUIRE X509 / SUBJECT / ISSUER / CIPHER` supported. cert/key are used when provided, otherwise a temporary self-signed certificate is generated (providing only one of them fails at startup).
- **Hybrid post-quantum TLS**: TLS 1.3 supports the standardized `X25519MLKEM768` key exchange group when the client TLS provider supports it. Classical X25519/P-256/P-384 and TLS 1.2 remain available. Connector/J uses its JVM's JSSE capabilities; no MySQL protocol extension is required. This does not claim post-quantum certificate signatures. See [TLS configuration](configuration.md#tls).
- **Authentication transport security**: `caching_sha2_password` and `sha256_password` full authentication require RSA-encrypted passwords on non-TLS connections; plaintext full authentication is accepted only over TLS.
- Account matching follows the MySQL 8.0.46 Host-first order for literal IP/hostname, CIDR, netmask, wildcard, and anonymous accounts; `CURRENT_USER()` returns the authorization ID actually matched. As a TCP-only server, wodenbase matches `localhost` accounts against numeric loopback peers (IPv4 and IPv6). This includes anonymous accounts: a more specific anonymous `''@'localhost'` takes precedence over a named `'user'@'%'`. Use explicit named loopback/localhost accounts when that anonymous-account precedence is unwanted.
- **Prepared statements**: strict single-statement PREPARE, full parameter typing, the global `max_prepared_stmt_count`, long data, server-side read-only cursors (process-level registry, throttled by `WB_CURSOR_*`), and prepared CALL with multiple result sets/OUT parameters. Opened cursor workers are isolated from later commands and expired EXECUTE deadlines while retaining connection cancellation. Each cursor FETCH refreshes cancellation state and applies the session execution deadline; idle expiry releases registry capacity and the streaming snapshot even if its connection sends no command. Input that cannot be prepared or contains multiple statements fails explicitly at the PREPARE stage and is never executed via text substitution.
- **Transport closure**: reset/error notifications cancel running SQL through
  the normal cooperative cancellation path. A graceful TCP write half-close
  preserves already submitted commands and their responses; it cannot be
  distinguished from a client process exit that also sends FIN. Such commands
  can retain transaction locks until completion or KILL.
- **`CLIENT_OPTIONAL_RESULTSET_METADATA`**: a real session-only `resultset_metadata={FULL|NONE}`; both PREPARE_OK and text/binary result sets carry `metadata_follows`.
- **Result column flags** for text queries and prepared statements distinguish stored numeric fields from expressions. Clients may add `NUM_FLAG` when decoding numeric types. `PART_KEY_FLAG` covers all declared index parts, including trailing columns of composite keys. Materialized derived tables and `MIN`/`MAX` expressions drop the input key flags. Only automatic `TIMESTAMP` fields carry `TIMESTAMP_FLAG`. Direct temporal `MIN`/`MAX` results retain their temporal type code and use the result character set for the display width.
- **Capability negotiation**: client flags are intersected with the server's advertisement. FOUND_ROWS, INTERACTIVE, MULTI_RESULTS, PS_MULTI_RESULTS, QUERY_ATTRIBUTES, and SESSION_TRACK are supported. Authentication uses a single factor, so the MFA bit is not advertised.
- **Protocol compression**: zlib and feature-gated zstd are supported; `zstd-compression` is enabled by default, so both are available in the default build. The master switch is `WB_COMPRESS_PROTOCOL` and the per-algorithm switches are `WB_COMPRESS_ZLIB` / `WB_COMPRESS_ZSTD`; when disabled, the corresponding capability is not advertised, and when both algorithms are negotiated, zstd is preferred.
- **Query attributes**: text/binary command parsing carries typed statement-level attributes readable via `MYSQL_QUERY_ATTRIBUTE_STRING(name)`; each new command clears the previous attributes.
- **Session tracking**: schema, configured system variables, and the state-change channel have real notifications; `session_track_gtids` / `session_track_transaction_info` accept only `OFF` and provide no GTID or transaction state/characteristics notifications.
- **Multi-statement responses**: with `CLIENT_MULTI_STATEMENTS` (including dynamic enablement via `COM_SET_OPTION`), statements execute one by one and return results with consecutive packet sequence numbers, and intermediate results set `SERVER_MORE_RESULTS_EXISTS`; affected rows, insert ID, warnings, and transaction state are preserved statement by statement. Syntax or execution errors keep the responses of already-succeeded statements and stop subsequent ones; mixes of DML, SELECT, CALL, and LOCAL INFILE are supported, and semicolon splitting respects quotes, comments, stored-program statement bodies, and the session `sql_mode`.
- **Utility commands**: `COM_RESET_CONNECTION`, `COM_STATISTICS`, `COM_PROCESS_INFO`, `COM_REFRESH`, `COM_DEBUG`, and strict `COM_SET_OPTION` are supported; unsupported refresh bits return 1235.
- **COM_BINLOG_DUMP / GTID**: supported (as a binlog source).
- **Connection management**: `WB_MAX_CONNECTIONS` (default 1000), `WB_LISTEN_BACKLOG`, `WB_HANDSHAKE_TIMEOUT`, `WB_MAX_ALLOWED_PACKET` (64 MiB, capped at 1 GiB), `WB_WAIT_TIMEOUT` / `NET_WRITE_TIMEOUT`; startup tries to raise `nofile` and clamps the effective connection count when the kernel hard cap is too low.
- **Large input**: LOCAL INFILE stages in governor-managed memory within 1 MiB, then migrates to a streaming spill file governed by the unified temporary-disk quota.

❌ **Not supported**: `mysqlsh` X Protocol.

---

## 2. Data Definition Language (DDL)

### Table DDL

#### Table DDL validation

- The server rejects `DROP TABLE ... ON`, `DROP TABLE ... PURGE` and `DROP TEMPORARY INDEX` before removing objects. Use [DROP TABLE](statement/ddl/drop-table.md), [DROP INDEX](statement/ddl/drop-index.md) and the [recycle bin](recycle-bin.md) controls.
- Keep LIKE separate from AS SELECT, table options and partition clauses. When a persistent LIKE target uses a session temporary source, the binlog carries the resolved CREATE definition.
- Explicit CTAS columns must have distinct names. The merged definition requires at least one visible column. Declare foreign keys using table-level FOREIGN KEY clauses. Column-level REFERENCES is rejected.
- Use [EXPLAIN ALTER TABLE](statement/ddl/alter-table.md#previewing-an-alter) to check the planned algorithm and metadata lock. FORMAT=JSON adds source leaf counts, lock details and recorded heap size estimates. The preview does not run data validation.
- Persistent partitioned CTAS supports GLOBAL indexes. [Unique B-tree indexes](statement/ddl/create-index.md) can enforce a scalar key with INCLUDE payload or the distinct array keys contributed by each row.

#### Supported table DDL

- **InnoDB-style table options** (`ROW_FORMAT` / `STATS_*` / `KEY_BLOCK_SIZE` / `MAX_ROWS` …): △ **accepted + persisted + echoed + physically ignored**. The `Row_Format` column of `SHOW TABLE STATUS` is backfilled from the persisted option (no longer hardcoded).
- **CTAS** supports declared columns, table options, partitions, IGNORE/REPLACE, CTEs, set operations, and derived tables. Both persistent and temporary targets load in chunks. Source operators can still materialize results. Inference uses catalog origin and outer-join nullability, with the full LOB range for unknown string bounds. Persistent CTAS uses an intent and deferred dictionary publication. The resolved CREATE and WRITE_ROWS share a GTID/XID transaction when binary logging is enabled.
- **Naming and size limits**: table/column identifiers and indexes declared in CREATE/ALTER TABLE or standalone CREATE INDEX are validated up to 64 characters (errno 1059). Tables have at most 1017 live columns (errno 1117). Tables, views, and sequences share one relational-name namespace, and concurrent CREATEs are double-checked under the catalog write lock. See [limits and enforcement gaps](limits.md). Quoted table-name components containing a dot, including dotted schema components in qualified table references, are explicitly rejected to avoid ambiguous binding. Database names remain available to structured namespaces such as AI models.
- **Generated columns** (`GENERATED ALWAYS AS`, VIRTUAL / STORED): ✅
- **Qualified table references**: `[database.]table` supports independently quoted components and numeric-looking names after the database qualifier. Hand-written LOCK, LOAD, maintenance, and ALTER paths enforce the same component boundaries; additional components and string literals cannot select another table. Quoted identifiers remain distinct from SQL keywords in routine declarations, assignment targets, histogram lists, and RETURNING aliases.
- **Intentional DDL differences**: generated columns and functional indexes may reference an AUTO_INCREMENT column after its value has been assigned. MODIFY without an explicit character set preserves the column's current character set. SHOW CREATE consistently uses backticks, including under ANSI_QUOTES. CHECK accepts numeric truth values; statically string-valued non-boolean expressions are rejected with 3812. Unsupported algorithm/lock combinations use 1846; a duplicate key encountered during cascading updates can use 1062 instead of MySQL's context-specific 1761, with statement rollback preserved.
  Foreign keys implement `MATCH SIMPLE`; unsupported `MATCH FULL` and
  `MATCH PARTIAL` return 1235 instead of silently applying SIMPLE semantics.
- **INSTANT DROP and LOB space**: dropping a column preserves old row layouts and their LOB data without rewriting the heap. OPTIMIZE TABLE or a physical COPY rebuild removes the dropped values and reclaims their LOB space; the instantaneous drop itself does not promise immediate disk reclamation.
- **Metadata differences**: SHOW FULL TABLES has seven columns, as documented in [SHOW TABLES](statement/metadata/show-tables.md). UPDATE_TIME tracks committed local INSERT/UPDATE/DELETE operations; uncommitted changes and rollback do not publish timestamps. This runtime statistic may be NULL after restart or TRUNCATE. User-view CREATE_TIME is persisted at creation and does not change merely because the server restarts.
- **TRUNCATE on a view**: returns 1347 (`not BASE TABLE`), preserving an explicit object-type diagnostic instead of MySQL's missing-table error 1146.
- **Expression defaults during ALTER**: column-dependent defaults are evaluated for existing rows during COPY, including partitioned tables and concurrent-write replay. RENAME COLUMN and CHANGE COLUMN rewrite dependent DEFAULT expressions along with generated expressions. A DEFAULT expression that references an AUTO_INCREMENT column is rejected with error 3768.
- **Adding AUTO_INCREMENT columns**: a compound ALTER can add the column and its key together, assigning values to existing rows and preserving the session increment/offset. Supported COPY plans allow concurrent writes, including `LOCK=NONE`, on Strict, Relaxed and Memory storage. Existing-row assignments survive replay, and publication advances the allocator highwater. Initial numbering follows the physical scan order.
- **CHECK constraints**: ✅ add, drop, enable, and disable. Adding an enforced CHECK or enabling an existing CHECK validates existing rows and returns 3819 if a row violates the constraint.
- **Foreign keys (FK)**: ✅ `RESTRICT`, `NO ACTION`, `CASCADE`, and `SET NULL`. `SET DEFAULT` is rejected, as in InnoDB.
- **Online CHECK / FK ALTER**: ➕ constraint-only ALTERs allow concurrent reads and writes by default, including CHECK add/enable/disable, FK add and DROP+ADD replacement, and atomic publication of multiple constraints. Preparation and publication use short write barriers. `LOCK=SHARED` allows reads and blocks writes, and `LOCK=EXCLUSIVE` retains exclusive semantics. Adding a NOT ENFORCED CHECK, disabling a CHECK, and dropping constraints need no validation scan. Mixed column/index/options/rename/partition actions use atomic online COPY where a physical generation is required.
  See [ALTER TABLE](statement/ddl/alter-table.md) for supported syntax and boundaries.
- **`ALTER TABLE ALGORITHM={INSTANT|INPLACE|COPY|DEFAULT}`**: ✅
  ➕ Column type changes within the supported range are online by default and also accept `COPY, LOCK=NONE`; supported plans cover strict/non-strict conversion, Memory storage, LOBs, partitioning, existing vector indexes, FULLTEXT and SPATIAL indexes. After three unsuccessful catch-up passes, online COPY may block writers through publication even with `LOCK=NONE`. See [Online Column Type Change](online-column-type-change.md).
  Algorithms are validated against the actual work: adding generated columns or columns with enforced CHECKs requires COPY, and dropping a column whose index rebuilds cascade requires INPLACE; encoding-compatible constraint tightening only scans for validation under strict mode. Valid composite actions publish one complete definition cohort, using online COPY when the existing metadata/index/constraint paths cannot represent the combination. Incompatible explicit algorithms return 1846 before modification. See [ALTER TABLE](statement/ddl/alter-table.md) for supported combinations.
- **Partial indexes**: ➕ `WHERE` predicates on CREATE INDEX, inline CREATE TABLE keys and ALTER TABLE ADD INDEX, including UNIQUE BTREE, FULLTEXT, SPATIAL, HNSW and IVF. The optimizer requires a conservative implication proof; primary keys and foreign-key backing indexes must remain complete. See [partial indexes](partial-indexes.md).
- **Online BTREE `ADD/CREATE INDEX` and `ADD PRIMARY KEY`**: ✅ Ordinary, unique, and primary key indexes allow concurrent DML during the Building phase by default, retaining sorted/bulk-load plus incremental catch-up; preparation and publication use read-compatible write barriers.
  Multi-index ALTERs that only add these indexes are also supported; `LOCK=SHARED` allows reads and blocks writes during the scan phase, and `LOCK=EXCLUSIVE` keeps exclusive access.
  The initiating statement always waits for Public or fails, regardless of `WB_DDL_ASYNC`, and never returns OK early.
  Primary key candidates are published together with NOT NULL after final validation; DML still runs under the old constraints during the build;
  when NULL/duplicate keys cause creation to fail, already committed business data is retained. wodenbase keeps the heap and does not rebuild a clustered table,
  and never converts NULL to a default value regardless of SQL mode. Old snapshots hide new indexes that do not yet cover themselves, uniqueness,
  and NOT NULL optimizer facts, and keep reading old data; other DDL boundaries such as physical generation switches may still return 1412.
- **Online publication admission**: `LOCK=NONE` retains short prepare/publication barriers. Supported online plans that require exclusive publication first fence new read-only statements while existing statement readers drain; new writers remain admitted until the full exclusive barrier begins. `performance_schema.metadata_locks` exposes this admission fence as pending `READ_DRAIN`, which never grants permission to modify metadata. Existing holders retain normal reentry rules. Final-tail retries may retain read admission fencing while replay permits writes; cancellation and metadata lock timeouts remove these fences.
- **Online FULLTEXT / SPATIAL creation**: ➕ standalone CREATE INDEX and index-only ALTERs allow concurrent DML by default and with `LOCK=NONE`, including atomic BTREE/FULLTEXT/SPATIAL additions. FULLTEXT builds its corpus baseline outside the write barrier; old snapshots use the heap when postings do not cover their view. SPATIAL builds partition-local R-trees. Explicit SHARED/EXCLUSIVE lock contracts are retained.
- **Online vector index creation**: ➕ HNSW and IVF CREATE INDEX and index-only ALTERs allow concurrent writes by default and with `LOCK=NONE`, including partition-local, typed, quantized and partial indexes. ANN graphs remain private until the committed tail and row registries are complete. Initial graph images are logged outside writer exclusion; candidate tails and Public catalog metadata share one commit decision. Construction or capture-budget failure aborts the DDL while retaining committed business data. `LOCK=SHARED` blocks writers and allows readers; `LOCK=EXCLUSIVE` retains exclusive access. Vector columns still require a declared dimension and NOT NULL.
- **Online property-graph access paths**: ➕ `CREATE [UNIQUE] GRAPH INDEX` and `CREATE GRAPH PROJECTION` allow concurrent reads and writes by default, with short preparation/publication writer barriers. New constraints apply only after successful publication. Projections maintain inserts, updates, label membership changes and deletes transactionally after publication. Jobs and cancellation use `WB_DDL_JOBS` / `CANCEL DDL JOB`; see [graph DDL limits](graph-rag.md#online-graph-ddl-operations). Node indexes accept one to eight typed properties. [Directional edge ranges](graph-queries.md#index-an-edge-range) use the online B-tree builder. Graph statements and `GRAPH_TABLE` are wodenbase extensions. Graph writes require session binary logging to be off.
- **DDL read concurrency**: ➕ ADD COLUMN without heap rewrite, encoding-compatible MODIFY, same-name
  CHANGE, and NOT NULL changes that only scan for validation under strict mode can run in parallel with existing ordinary reads and not-yet-consumed
  streaming cursors; FIRST/AFTER within the supported range and column changes are published atomically.
  Single-action column comment/default/visibility, index visibility, and table options/storage attributes/auto-increment options likewise use
  read-compatible barriers. Explicit `LOCK=EXCLUSIVE` still excludes readers.
  Column/generated-column changes that require a physical rewrite, rebuilds, and some partition publications still wait for readers, so not every
  `ALTER TABLE` can be called read-nonblocking. See [ALTER TABLE](statement/ddl/alter-table.md).
- `information_schema.WB_DDL_JOBS` keeps the most recent 64 COPY jobs in COMMITTED/FAILED/CANCELLED terminal states, so background errors no longer vanish into logs; online change-log capacity is charged to
  `DdlOnlineLog`, and budget failure aborts the DDL instead of allowing ungoverned memory growth.
- **Parallel B-tree and FULLTEXT `ADD/CREATE INDEX`**: ➕ supports `CREATE /*+ PARALLEL(n) */ INDEX`
  and `ALTER /*+ PARALLEL(n) */ TABLE ... ADD INDEX`; this hint is a wodenbase extension,
  `NO_PARALLEL` can force serial execution. Persistent online and offline FULLTEXT builds support
  parallel scanning, tokenization, sorting, spill consolidation, and leaf writes;
  explicit parallel requests for other index types return 1235.
- **`RENAME TABLE`**: ✅ cross-database renames supported; an existing source renamed to the same normalized name returns 1050, and a missing source returns 1146. Multiple pairs remain atomic.
- **DDL recovery** uses the data dictionary and WAL, with operation-specific journals for CTAS, COPY, and partition reorganization. Persistent RENAME TABLE and RENAME INDEX update catalog names while stable IDs preserve physical paths. TRUNCATE publishes a fresh empty physical identity. DROP and TRUNCATE can retain the old data in the [recycle bin](recycle-bin.md) or retire it for cleanup after publication.
- **Temporary table DDL**: CREATE/DROP TEMPORARY do not implicitly commit, but the object operations are not rollbackable (ROLLBACK
  warnings 1751/1752). ALTER, CREATE INDEX, DROP INDEX and TRUNCATE implicitly commit. Execution errors such as an unsupported build algorithm can therefore leave earlier DML committed. If this commit drops a temporary target via ON COMMIT DROP, the statement fails with 1146 and leaves a same-name permanent table untouched. See [temporary ALTER](statement/ddl/alter-table.md#session-temporary-tables).
- **Temporary table scope**: session-private and taking precedence over same-name persistent tables, supporting LIKE/CTAS, generated columns, CHECK,
  B-tree/functional indexes, transactional DML, and SAVEPOINTs; temporary-table FKs and partitioning are explicitly rejected.
  By default each session is limited to 1024 tables, 1 GiB allocated heap/LOB/index space, and 64 MiB undo,
  configured via `WB_SESSION_TEMP_{TABLE,STORAGE,UNDO}_LIMIT`; exceeding the limits returns 1114.
  Rollback may retain reusable pages; TRUNCATE/DROP releases the storage quota.
  `ON COMMIT {PRESERVE ROWS|DELETE ROWS|DROP}` is a wodenbase extension.
- **ENGINE**: `wodenbase`/`InnoDB` select the native engine. `MyISAM` is accepted by default as a logical-import spelling and converted to native transactional storage with warning 1235; table metadata and binlog DDL use `InnoDB`. This covers CREATE TABLE, temporary tables, CTAS, and explicit partition/subpartition ENGINE options, including ALTER partition definitions. No startup switch is required. `SHOW ENGINES` still advertises only `wodenbase`/`InnoDB`; other names return 1286. `SET default_storage_engine=MyISAM` and `SET default_tmp_storage_engine=MyISAM` remain rejected. See [engine conversion](statement/ddl/create-table.md#engine-conversion-for-logical-imports).
- **`ANALYZE TABLE t1, t2, ...`**: ✅ multi-table ordinary sampling returns status per table;
  `ANALYZE TABLE t PARTITION (p0,p1)` supports specifying partitions; UPDATE/DROP HISTOGRAM is limited to a single table.
- **COMMENT length hard validation**: ✅ table 2048 / column 1024 / index 1024 / partition 1024 characters, independent of sql_mode (errno 1628/1629/1688/1793)

### Index Types

| Type | Status |
|---|---|
| B-tree (including unique, composite, covering INCLUDE, prefix, functional/expression, and invisible indexes) | ✅/➕ |
| Descending B-tree key parts | △ `DESC` is retained with a warning. Physical keys use ascending encoding, so mixed-direction order can require a sort. |
| JSON multi-valued index | ✅ |
| FULLTEXT (natural-language and Boolean modes) | ◑ BM25 scoring, stopwords and phrase boundaries can differ from MySQL. Query expansion uses bounded BM25 feedback. The mixed and Jieba parsers, BM25F, FT_TOKENS, FT_TOKEN_TRACE, FT_EXPLAIN and FT_HIGHLIGHT are [wodenbase extensions](fulltext-search.md). |
| SPATIAL (persistent R-tree) | ✅ |
| HNSW vector index (`USING HNSW`) | ➕ see [§9](#9-vector-search) |
| IVF vector index (`USING IVF`) | ➕ see [§9](#9-vector-search) |

LIKE access paths follow the column collation: pure literals/fixed prefixes can
use B-trees (including composite, prefix, and functional indexes) and string
Zone Maps, always with residual rechecking. An existing single-column
`FULLTEXT ... WITH PARSER ngram` index can safely prefilter prefixless LIKE
when `like_ngram_prefilter=on`; ordinary FULLTEXT is not treated as a LIKE
substring index. `MATCH` AND/OR/NOT, zero-score comparisons, multiple MATCH
occurrences, and prepared `AGAINST(?)` all retain full boolean semantics.

Restricting MATCH predicates can read current partition-local postings
with logical corpus statistics. Historical reads and uncovered partial
indexes use visible documents at the cost of a corpus scan. Token equality follows the indexed
column's collation, including case and accent sensitivity. BM25 scores do not
promise numeric equality with MySQL; see
[Full-Text Search](fulltext-search.md) for operators, configuration, and limits.

Immutable backup queries support FULLTEXT filtering and score projection using
MVCC-visible text, including when the base contains unresolved prepared XA
changes. See [FULLTEXT backup queries](backup-and-recovery.md#51-fulltext-queries).

### OPTIMIZE TABLE

`OPTIMIZE [LOCAL | NO_WRITE_TO_BINLOG] TABLE t [, ...]` performs a synchronous
online physical rebuild that reclaims heap, B-tree, and LOB space left behind
by DELETE/UPDATE, rebuilds FULLTEXT, SPATIAL, and HNSW/IVF indexes, collapses
the INSTANT row layout, and refreshes statistics and Zone Maps. Ordinary
tables, partitions, and subpartitions are supported. Whole-table OPTIMIZE
rebuilds GLOBAL B-trees and their leaf bindings together with the heap.
The logical object identity, definitions, constraints, and auto-increment
counters survive a physical generation switch. Each successful table
returns `status / OK`; a failure returns the error plus `Operation failed`
while the remaining targets continue; cancellation aborts the statement. Binlog
records only successful targets, LOCAL/NO_WRITE_TO_BINLOG skips logging the
maintenance statement, and shadow-row writes are never replicated as business
rows.

The build and the first three catch-up passes allow ordinary DML.
If publication still cannot proceed, OPTIMIZE blocks writes to drain
outstanding changes before taking the exclusive publication lock. This
write pause can exceed the final replay budget. The exclusive replay
retains its entry, byte and time limits. Long transactions may make the switchover wait or time out; RR
snapshots that began on the old physical generation return 1412 when accessing
the table after the switch and should reopen the transaction. Disk sync
duration is not covered by a hard cap in the replay time budget.

Online optimization is currently unsupported for Memory durability,
temporary tables, and system tables;
it reports a clear error instead of degrading into a fully blocking offline
rebuild. Empty tables still retain the necessary page/index metadata, so space
does not drop all the way to zero. Optimization needs extra disk space for the
old and new storage to coexist; concurrent writes may leave a small amount of
new fragmentation in the new generation. `ALTER TABLE ... OPTIMIZE PARTITION`
keeps its separate behavior. See [OPTIMIZE TABLE](statement/admin/optimize-table.md)
for syntax and operational limits.

### Partitioning

**✅ RANGE / LIST / HASH / KEY + COLUMNS variants.**

- wodenbase adds `GLOBAL` BTREE indexes. An explicitly global primary or unique key can omit partitioning columns and still enforces uniqueness across the entire table. Ordinary MySQL syntax keeps the local-index rule. Reorganization and exchange maintain global bindings, and removing partitioning converts global indexes to ordinary indexes. See [CREATE INDEX](statement/ddl/create-index.md).
- Partition column/expression types are always strictly validated under MySQL 8.0 rules; no runtime switch that would change persisted routing semantics is provided anymore.
- Storage IDs are assigned only to physical leaf partitions; RANGE/LIST parents of two-level partitioning are pure logical nodes and create no empty heap. See [§11](#11-storage-engine-and-persistence) for the current format versions.
- KEY supports `ALGORITHM=1/2` (default 2) and LINEAR bucket mapping; write routing and equality pruning share the same column hash. `KEY()` automatically picks the primary key, or the first all-NOT-NULL unique key when there is no primary key.
- KEY / LINEAR KEY use wodenbase's own deterministic column hash, so concrete physical partition placement is not guaranteed to match MySQL. Logical data restored across engines is re-routed by the target engine; programs relying on explicit `PARTITION(pN)` targeting must not assume identical physical buckets between the two engines.
- HASH uses mathematical unsigned modulo for unsigned values, without MySQL's signed-bit reinterpretation. Constant partition expressions are a supported extension. Subpartition counts must be uniform across logical partitions; unequal counts return 1485. `information_schema.PARTITIONS.CREATE_TIME` reports the parent table's creation time rather than a separate partition lifecycle timestamp.
- RANGE / RANGE COLUMNS write routing uses binary search over ordered boundaries; equality, NULL-safe equality, IN, range, AND/OR, and contradictory predicates share the pruning path, and an empty partition set opens no heap. A parent partition and its HASH/KEY subpartition can be pruned simultaneously down to one physical leaf under a full equality key. Integer `DIV` is allowed in partition expressions; `/`, bitwise operators, and LIST `DEFAULT` are explicitly rejected.
- Repartitioning DDL is **crash safe**: streaming build-then-swap (COALESCE / REORGANIZE / REPARTITION / REMOVE PARTITIONING / ADD PARTITIONS), with the persistence phase fixed at `INTENT / SNAPSHOT_BUILD / CATCH_UP / QUIESCE / SWAPPED / CLEANUP / DONE|FAILED`; startup recovery idempotently rolls forward or back according to the physical generation in the catalog. `CANCEL DDL JOB <job_id>` is accepted only before the swap; status and progress are in `information_schema.WB_DDL_JOBS`.
- `REBUILD PARTITION` rewrites only the target physical leaves into a new storage generation, compacting heap/LOB and rebuilding local indexes in bulk; `OPTIMIZE PARTITION` additionally analyzes only the target leaves — unselected leaves are not scanned; `CHECK PARTITION` validates row-routing membership and heap/B-tree equivalence.
- Supported REBUILD/OPTIMIZE/REPAIR/TRUNCATE and row-moving partition operations with BTREE, FULLTEXT, vector or SPATIAL indexes admit concurrent writes by default and with `LOCK=NONE`; private preparation precedes short exclusive prepare/publication barriers. TRUNCATE removes selected-leaf rows at publication, including concurrent commits; retained-leaf writes survive. Other moving operations replay committed changes. Explicit `LOCK=SHARED/EXCLUSIVE` preserves the requested blocking behavior. CHECK PARTITION with supported BTREE/FULLTEXT/SPATIAL indexes validates outside the write barrier, retrying changed inputs before publishing its check status.
- EXCHANGE with or without validation admits writes on both participants during snapshot validation by default and with `LOCK=NONE` for supported BTREE/FULLTEXT/SPATIAL shapes. It retries on concurrent changes before a short dual-table exclusive publication. Heap, LOB and Zone Map physical identities remain unchanged; unrelated dirty files are not flushed. FULLTEXT counter families are prepared in unreachable namespaces and commit with the ownership swap. Vector ownership transfer, mismatched physical index identities and different physical generations fail explicitly before publication.
- `CHECK TABLE` validates B-tree and SPATIAL structure without a full-scan exclusive handle or topology latch. It compares global index entries with rows in the active heaps and checks global uniqueness. [EXTENDED](statement/admin/check-table.md) also compares local index contents with keys and stored values regenerated from the heap snapshot. Concurrent mutations invalidate the scan and trigger bounded retries. LOB structure is checked in bounded page batches, with snapshot-pinned row and chain validation.
- `ANALYZE PARTITION` persists per-leaf row counts, heap pages, column/index sketches, and check status; the CBO merges costs over the pruned leaf set. Partition-wise hash join is enabled when the topology is identical and the equality join covers the full partition key, and partition-wise aggregate when `GROUP BY` covers the full partition key.
- `ALTER TABLE ... ANALYZE PARTITION` permits writes during its pinned statistics scan by default and with `LOCK=NONE`. Aligned global deltas refresh the population baseline without combining leaf counts from different snapshots; busy scans preserve their baseline and live deltas.
- Partition bulk DML, physical DDL, and partition statistics workspaces (including per-partition builders and leaf page lists) are charged to the unified governor categories `PartitionDmlBatch`, `PartitionDdl`, and `PartitionStats` respectively; current values and rejection counts are exposed via `SHOW STATUS`, `information_schema.WB_MEMORY_ADVISOR`, and the memory summary views.
- Per-partition physical options: `ENGINE` accepts the `wodenbase`/`InnoDB` current-engine aliases and converts `MyISAM` with warning 1235; partition engine aliases are not persisted and binlog DDL uses `InnoDB` for the converted spelling; `DATA/INDEX DIRECTORY`, `TABLESPACE`, `MAX_ROWS`, `MIN_ROWS`, and `NODEGROUP` return explicit not-supported errors and are never silently ignored.
- FULLTEXT, SPATIAL, HNSW, and IVF can be used on partitioned tables; this is a wodenbase extension enabled by default that no longer requires a runtime switch.

### Views (VIEW)

**✅ `CREATE` / `OR REPLACE` / `ALTER` / `DROP VIEW`.**

- Column aliases, `IF NOT EXISTS`, view expansion, cycle detection, and explicit depth limits: 32 expanded view levels and at most 16 residual non-mergeable query levels.
- **Semantic definition persistence**: the query AST parsed at CREATE/ALTER is saved to the catalog and shared via immutable objects; execution uses that AST. The SHOW CREATE text is for display only. Quoting/escaping semantics from creation survive SQL mode changes and restarts; the view dependency key includes a digest of the query semantics.
- **Online view DDL**: ALTER VIEW and CREATE OR REPLACE VIEW publish complete definitions without waiting for readers' transactions to end. View references bind immutable definitions before execution; a later statement in the same transaction may observe a newly published definition. Repeatable-read data snapshots do not freeze view definitions. Applications that require identical definitions across statements must coordinate view changes with their transactions.
- **Encoding resource bounds**: semantic query encoding is capped at 64 MiB, 1,000,000 JSON containers, and 4,000,000 scalars. Scalar expression depth is 1,024 and SELECT nesting is 63; semantic query depth is `1,024 + 63 = 1,087`, and encoded JSON depth is `4 × (1,024 + 1,087) = 8,444`. The compiled-expression depth limit of 64 is separate: deeper admitted expressions use the stack-extending scalar evaluator. Exceeding the encoding limits returns a clear error before the catalog write; corrupted or unknown-version semantic queries fail at catalog read time instead of being replaced with an empty query. Encoding capacity is charged to SystemMetadata; decode scratch space and stack segments are charged to ParserTransient.
- **ALGORITHM tri-state**: `MERGE` / `UNDEFINED` / `TEMPTABLE` (genuinely materialized under `no_merge`).
- **SQL SECURITY DEFINER / INVOKER**: ✅ the read path switches the privilege account. EXPLAIN additionally requires the caller to hold SHOW VIEW on referenced views and SELECT on their recursive dependencies; DEFINER execution privileges do not authorize plan disclosure.
- **WITH CHECK OPTION** (LOCAL / CASCADED): ✅ genuinely enforced (post-DML image evaluation, failure 1369), including IN/EXISTS/scalar/ANY/ALL subquery predicates. Row-independent subqueries are materialized once per statement; correlated checks use each candidate post-image. Checks use the final image after BEFORE triggers and generated-column evaluation, including INSERT IGNORE filtering.
- Single-target view UPDATE/DELETE inherits view ordering unless the outer statement supplies its own order. Function references in the view keep their defining context in DML, CHECK OPTION and CREATE TABLE AS SELECT.
- **Updatable views**: single-table INSERT / UPDATE / DELETE ✅, including nested views with wildcards and renamed columns. Computed projection columns remain readable in DML predicates, while writes to those columns report 1348. As an extension, an explicit INSERT list containing only real columns can use base-table defaults even when the view also projects computed columns. REPLACE rejects deletion of conflicting rows outside the view with error 3059. Hidden base-table columns cannot be accessed via DML/locking reads.
- **Read-side views**: multi-table UPDATE/DELETE may materialize aggregate or otherwise non-updatable views used only as read sources; writing such a view remains an error. Correlated WHERE subqueries in single-table views remain a supported extension: DML selects candidates from the statement read view, and CHECK OPTION evaluates candidate post-images.
- **Maintenance**: CHECK TABLE validates view dependencies; ANALYZE/OPTIMIZE/REPAIR report that a view is not a base table. FLUSH TABLES accepts view names.
- **Non-recursive CTE views**: multiple references share the materialized result; recursive CTE views still fail explicitly with 1235.
- **Locking reads**: simple updatable views, mergeable INNER/LEFT/RIGHT JOIN views, and their supported joins with base tables support real row locks and NOWAIT/SKIP LOCKED; supported NATURAL and USING joins preserve separate lock targets. Window queries lock contributing inputs before ranking. Lateral sources and unsupported grouped or derived shapes are rejected. Lock clauses inside a view definition fail explicitly with 1235 at CREATE/ALTER instead of being silently ignored.
- **Dependency revalidation**: ALTER/REPLACE VIEW propagates invalidation and rebinds dependent views; DROP DATABASE invalidates cross-database dependencies; missing dependencies report 1356.
- **Normalized definition echo**: `SHOW CREATE VIEW` / `IS.views.VIEW_DEFINITION` echo the normalized definition (identifier backquoting, `db.tbl` qualification, `*` expansion, adding `AS alias`); supported forms include left-associated joins, aggregate aliases, ordered GROUP_CONCAT, common ranking and aggregate windows with ROWS or RANGE frames, simple derived tables, scalar and IN/EXISTS subqueries, a single inlined CTE and two-arm set operations. Unsupported shapes such as multiple named windows and MATCH retain their original SQL. See [dump interoperability](#view-dependencies-in-mydumper-dumps) for checksum limits.
- **Column types frozen at CREATE**: expression column types and nullability are determined when the view is created.
- **Join-view DML**: single-base-table UPDATE over INNER/CROSS JOIN views with direct column projections is supported, including NATURAL/USING joins, preserving the join and WHERE conditions; duplicate matches modify each target row only once; cross-base-table assignments report 1393 and DELETE/REPLACE report 1395. Single-base-table INSERT with an explicit column list remains supported. Outer joins, computed columns, extra outer joins, CHECK OPTION/RETURNING on join views, and nested views over join views remain explicitly restricted. NATURAL/USING join-view INSERT remains restricted.
- **View definition and dependency behavior**: TRIM special syntax round-trips through normalization; wildcard metadata follows logical column order and excludes dropped/INVISIBLE columns; recreated column names resolve to their current types and character metadata; multi-object DROP VIEW deletes in a single catalog transaction after unified validation; dependent views are revalidated after function rebuilds; source views of INSERT…SELECT go through expansion and privilege validation; CHECK OPTION on non-updatable views reports 1368.
- **Retained differences**: SHOW CREATE VIEW keeps the correct full output column-name list so explicit column names are not lost on rebuild; FOR UPDATE on aggregate or materialized views remains explicitly rejected (1235) rather than disguising unimplemented base-table row locking as success.

### Other Objects

| Object | Status | Highlights |
|---|---|---|
| **DATABASE / SCHEMA** | ◑ | Database creation supports character sets, collations, and `[DEFAULT] ENCRYPTION='N'` (including the MySQL version comment); `'Y'` returns an explicit not-supported error — no at-rest storage encryption yet |
| **Stored procedures / functions** | ✅ | `CREATE/ALTER/DROP`, `CALL`, full procedural language (see [§7](#7-stored-routines-triggers-and-events)) |
| **Triggers** | ✅ | BEFORE/AFTER × INSERT/UPDATE/DELETE, FOR EACH ROW |
| **Event scheduler** | ✅ | `CREATE/ALTER/DROP EVENT`, background scheduler thread |
| **Sequences / SEQUENCE** | ➕ | PostgreSQL-style CREATE/ALTER/DROP, SHOW SEQUENCES, `nextval/currval/lastval/setval` |
| **TABLESPACE** | ❌ | DDL and named-tablespace options return 1235; no name catalog or dedicated SHOW/IS echo is registered |
| **RESOURCE GROUP** | ❌ | CREATE/ALTER/DROP/SET return 1235; no resource-group catalog is registered |

### Data Types

| Type Family | wodenbase Status | Relationship to MySQL 8.0.46 |
| --- | --- | --- |
| TINYINT/SMALLINT/MEDIUMINT/INT/BIGINT | ✅ | Includes UNSIGNED, ZEROFILL metadata, AUTO_INCREMENT |
| FLOAT/DOUBLE/DECIMAL | ✅/◑ | DECIMAL covers `(65,30)` and exact expressions never fall back to floating point; mixed string/scientific-notation/FLOAT/DOUBLE coercion still follows approximate-number rules and continues to be diffed |
| CHAR/VARCHAR, BINARY/VARBINARY | ✅ | Character sets, collations, PAD SPACE/NO PAD, and the column `BINARY` attribute participate in comparisons and indexes |
| TEXT/BLOB four tiers | ✅ | LOBs can be externalized with optional LZ4; the physical format is not InnoDB |
| DATE/TIME/DATETIME/TIMESTAMP/YEAR | ✅/◑ | fsp 0–6, sql_mode, named time zones; TIMESTAMP extends through 9999-12-31 23:59:59.999999 UTC |
| ENUM/SET/BIT | ✅ | Enum ordinals, SET bitmasks, and binary bit aggregates are supported; ENUM/SET `BINARY` selects the effective character set's binary collation |
| JSON | ✅/◑ | Binary JSONB, JSON_TABLE/MVI/functions; the internal format is not identical to InnoDB binary JSON |
| GEOMETRY family | ◑ | SRID+WKB, common functions, and spatial indexes work; see GIS boundaries |
| VECTOR(n) | ➕ | MySQL 8.0.46 Community Server has no equivalent type |

The UCA 9.0 collations implemented for SQL use are `utf8mb4_0900_ai_ci`, base `utf8mb4_0900_as_cs` (primary/accent/case levels), and `utf8mb4_0900_bin`. Other registered `utf8mb4_*0900*` variants, including locale-tailored variants, return error 1235 when selected by name or handshake ID and are not marked compiled in collation metadata. They do not silently fall back to approximate Unicode comparisons.

Base UCA 5.2 (`*_unicode_520_ci`) collations use Unicode 5.2 primary weights,
MySQL's eight-element expansion limit, supplementary and implicit weights,
and PAD SPACE semantics, including comparisons, indexes and `WEIGHT_STRING`.
Unimplemented locale-tailored legacy UCA variants and `latin1_general_cs`
are rejected with 1235 instead of using approximate weights. Use an
implemented Unicode collation or an explicitly selected binary collation
such as `gbk_bin` when only byte ordering is required. A conversion or
introducer that selects an unimplemented default collation is also rejected;
charset encoding support alone does not imply locale comparison support.

GBK and GB18030 support their default `gbk_chinese_ci` and
`gb18030_chinese_ci` collations, including `SET NAMES`, comparisons, LIKE,
indexes and weight strings. GB18030 uses MySQL 8.0.46's GB18030-2005 mappings;
web-encoding extensions such as standalone `0x80` are not accepted. latin1
binary ordering uses latin1 character codes, and legacy case conversion
respects the source charset's repertoire. See [Character sets and collations](character-sets.md).

BOOLEAN is a TINYINT-compatible alias. wodenbase does not implement the physical
row formats of the MySQL storage engines; `ENGINE=InnoDB` is a compatibility
alias for the native wodenbase engine.

### Expressions and Operators

`LOCATE` / `INSTR` / `POSITION` use the haystack's collation and compare
windows with the needle's encoded byte length, following MySQL 8.0.46.
Consequently `LOCATE('a','á') = 0`, `LOCATE('á','á') = 1` under the default
AI/CI collation, and `LOCATE('ss','ß') = 1` because both operands occupy two
UTF-8 bytes. Equality, LIKE and full-text term keys retain their own contracts.

- ➕ The parser also accepts standalone `OFFSET`, optional derived-table aliases,
  `VALUES` rows without `ROW`, leading empty statements, and plural `EXTRACT`
  units. These forms have defined semantics and are retained as extensions.
- A direct reference to a derived column reports the derived alias in the
  MySQL `table` field. Mergeable projections retain the inner label spelling.
  For materialized blocks such as `DISTINCT`, grouped queries and inner
  `LIMIT`, the outer reference supplies the label. An explicit outer alias
  takes precedence. The protocol reports the derived output as `org_name`
  while catalog type inference retains the underlying column.
- Derived output names may repeat. Positional results and unambiguous
  projections remain usable; referencing an ambiguous derived column returns
  error 1052 instead of rejecting the whole derived table with 1060.
- Quoted literals preserve raw client-charset octets in INSERT, UPDATE and
  comparisons against binary columns;
  invalid text units produce warning 1300, and strict text-column assignment
  rejects invalid data. Invalid identifiers and explicit invalid hexadecimal
  charset introducers remain errors. Inert comments do not require valid
  client-charset encoding. NUL in a line comment is a syntax error.
  PyMySQL and mysqlclient defaults can store arbitrary BLOB bytes. Setting
  `binary_prefix=True` makes the binary intent explicit and avoids treating
  those bytes as a text literal. SQLAlchemy also accepts this optional setting
  as `?charset=utf8mb4&binary_prefix=true` in its MySQL connection URL.
- `CAST`/typed `CONVERT` reject column-only target types such as `TEXT`,
  `VARCHAR`, `VARBINARY`, and `BLOB`; use `SIGNED`, `CHAR`, or `BINARY` as
  appropriate. `INT`, `INTEGER`, and `BIGINT` remain native aliases of the
  signed 64-bit cast. Native vector casts remain available.
- ✅ Parsing follows the MySQL 8.0 `expr / bool_pri / predicate / bit_expr / simple_expr`
  hierarchy; covers right-recursive `BETWEEN`, `LIKE/REGEXP/IN/IS` predicate
  constraints, logical `XOR`, bitwise or/and/shift, `^`, `DIV/MOD`, `!`, `~`,
  and mixed precedence with the user-variable `:=`.
- ✅ The parsing semantics of `PIPES_AS_CONCAT`, `HIGH_NOT_PRECEDENCE`, and `ANSI`
  enter the parser/plan-cache key; switching the session mode after PREPARE does
  not reinterpret the original AST.
- ✅ Keyword functions such as `UTC_TIMESTAMP` and `CURRENT_USER` support both
  bare and parenthesized syntax. `IGNORE_SPACE` (also implied by `ANSI`) governs
  lexer-sensitive function names in expressions and identifier positions.
  Quoting or qualifying those names preserves stored-routine lookup.
  Temporal precision arguments are checked during parsing, including PREPARE.
- ✅ `||` is fixed at parse time as either logical `OR` or string `CONCAT`;
  persistent expressions such as views, CHECK, generated
  columns, and partitions use mode-independent normalized SQL.
- ✅ `!`, `&&`, default-mode `||`, and in-expression `:=` produce the MySQL 8.0.46
  1287 warning, preserving source order; SQL/protocol PREPARE emits it once only
  when preparation succeeds.
- ✅ Migrated expressions generate a fixed-width result-type descriptor at binding
  time; numeric/DECIMAL, signed/unsigned control flow, temporal FSP, fixed system
  functions, and plain vs. DISTINCT/vectorized aggregates share the same type
  algebra. Compiled expressions retain the descriptor after constant folding, and
  prepared statements, empty results, and CTAS no longer infer types backward from
  the values returned at runtime. `div_precision_increment` and `group_concat_max_len`
  are part of the plan-cache semantic key.
- Classic protocol column definitions distinguish the display size of a
  literal `DATE_FORMAT` mask from the space needed to render its values.
  `COUNT` advertises a display width of 21. A temporal field referenced
  through a mergeable derived table uses the result character set and
  retains its temporal type and fractional precision. A stored temporal
  field or a field behind a materialization boundary uses binary metadata.
- With `group_concat_max_len` above 512, a direct `GROUP_CONCAT` expression
  reports `MYSQL_TYPE_LONG_BLOB`. A materialized derived field reports
  `MYSQL_TYPE_BLOB` and the BLOB flag. Text field display lengths account
  for the input and result character sets. These protocol lengths do not
  change the execution byte limit.

---

## 3. Data Manipulation Language (DML)

### INSERT Family

**✅ Multi-row INSERT, `IGNORE`, `REPLACE`, `ON DUPLICATE KEY UPDATE` + 8.0.19 row aliases, and the `PARTITION` clause.** ODKU with at least 64 rows and no partitioning/AUTO_INCREMENT/FK/triggers/RETURNING batches writes at the earliest conflict boundary by default; `WB_BATCH_ODKU=0` falls back to the row-by-row oracle; when the safety gate is not met, the old path is taken automatically.

AUTO_INCREMENT uses a MySQL 8.0-style persisted tiering: an atomic in-memory
counter per table performs allocation, high-water changes are written as
compact redo, and checkpoints merge into `mysql.innodb_dynamic_metadata`;
recovery merges the DD baseline followed by subsequent redo. There is no
per-table `.ai` file, and ROLLBACK does not reclaim allocated values.

Exact generated-ID sequences and gap positions are not guaranteed to match
InnoDB. `INSERT IGNORE` may consume a candidate on a duplicate, while ordinary
`ON DUPLICATE KEY UPDATE` can probe the conflict before allocating a candidate.
References to the proposed auto-increment value still allocate that value.
`LAST_INSERT_ID()` describes the actual successful insert; applications must
not infer row counts or replay identity mappings from sequence gaps.
The compatibility variable `innodb_autoinc_lock_mode` does not select an
InnoDB reservation algorithm in wodenbase. MySQL replication remains ROW/FULL only.

Closing the loop on MySQL 8.0 semantics:

- **sql_mode-aware numeric/string coercion**: strict out-of-range 1264 / overlong 1406 hard errors; non-strict saturating clamp/truncation + warnings 1264/1265. Numeric, string, and temporal writes follow consistent conversion rules. Session and global default `sql_mode=ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION`; an explicitly empty mode and new sessions inheriting an empty global mode both execute in non-strict mode.
- **Omitting a NOT NULL column without default**: strict reports 1364; non-strict stores the implicit default + warning 1364 (distinct from 1048 for an explicit NULL).
- **Explicit NULL into NOT NULL**: strict mode reports 1048; non-strict multi-row INSERT and
  INSERT…SELECT are fixed to store the type's implicit default with warning 1048, while single-row VALUES/SET still reports 1048,
  aligning with MySQL's statement-shape distinction.
- **OK packet info text**: `Records: N Duplicates: D Warnings: W` (multi-row VALUES / with modifiers / INSERT…SELECT).
- **`NO_AUTO_VALUE_ON_ZERO`**: ✅ genuinely effective (an explicit 0 is stored as-is; only NULL triggers auto-increment).
- **`LAST_INSERT_ID(expr)`**: sets the session last_insert_id side effect.
- **`@@identity` / `@@last_insert_id`**: session-only synonyms for the
  `LAST_INSERT_ID()` value, with session/local reads, integer assignments,
  unsigned 64-bit results, and SHOW/performance_schema visibility. Negative
  integer assignments clamp to zero with warning 1292; non-integer assignments
  report 1232 and DEFAULT reports 1230. SET does not publish an OK-packet insert ID.
- Column charset representability is strongly validated at INSERT with 1366.
- **`INSERT DELAYED`**: △ accepted + warning 1287.

### REPLACE (MySQL 8.0 Compatible)

**✅** Requires both INSERT + DELETE privileges; `REPLACE … ON DUPLICATE KEY UPDATE` reports 1064 (no silent degradation). The proactive-probe fast path deletes conflicting rows before inserting, and auto-increment advances only once (aligned with MySQL). Multiple unique keys delete multiple rows at once; deleting conflicting rows fires DELETE triggers + FK parent-side cascades; conflicts on partitioned tables disambiguate RowIds with a single-partition prune set.

### LOAD DATA / LOAD XML

**✅/◑ `LOAD DATA [LOW_PRIORITY|CONCURRENT] [LOCAL] INFILE`**:

- `CHARACTER SET` input transcoding, column lists containing `@user_var`, `SET col={expr|DEFAULT}`, the disabled semantics of `ESCAPED/ENCLOSED BY ''`, sql_mode-aware coercion, column-count mismatch warnings 1261/1262, and the OK packet `Records/Deleted/Skipped/Warnings`.
- `FIELDS` / `COLUMNS` options `TERMINATED BY`, `[OPTIONALLY] ENCLOSED BY`, and `ESCAPED BY` may appear in any order, once each; duplicate options are rejected.
- Retained integrity policy: LOCAL input does not implicitly replace undecodable bytes with `?`, skip foreign-key violations, or skip rows outside an explicit `PARTITION` set. These cases return 1366, 1452, or 1748 and roll back the statement. Correct the source data or partition selection before retrying.
- `local_infile` OFF gating with ER 3948; non-LOCAL goes through `secure_file_priv` validation ER 1290 + requires the FILE privilege; LOCAL is exempt from FILE.
- Performance: default strict + no special features take the parallel chunked fast path; SET/@var/charset/XML usage, vector indexes, foreign-key enforcement, or a non-strict sql_mode use the general transactional batch path. Vector indexes are query-ready when the import commits and use the INSERT recovery journal.
- **✅ `LOAD XML [LOCAL] INFILE ... ROWS IDENTIFIED BY '<tag>'`**: attribute-style / nested / `<field name=>` — three forms.

### UPDATE / DELETE

- **Single-table UPDATE / DELETE + ORDER BY + LIMIT**: ✅ candidates carry the partition `storage_id` throughout; sort-key errors are not demoted to NULL, and huge LIMITs are not preallocated from the user value; unordered small LIMITs stop early while streaming, and ordered paths support forward/reverse indexes, partition-local index merges, bounded TopN, and spillable sorts for large K, writing row by row in candidate order. UPDATE LIMIT counts matched rows and DELETE LIMIT counts successfully deleted rows; both OFFSET spellings are rejected with 1064.
  Without ORDER BY, heap processing order is unspecified. Key renumbering can encounter an immediate uniqueness conflict; use explicit ascending or descending key order as appropriate.
- UPDATE assignment targets accept `column`, `table.column`, and `database.table.column` (for example `UPDATE db.t SET db.t.c=1`). When qualifying an aliased target, use its alias. Mismatched database/table prefixes are rejected.
- **Multi-table UPDATE / DELETE**: ✅ inner/cross/comma joins + LEFT JOIN targets on both sides. Only genuinely matched rows on the non-preserving side are writable; NULL-padding virtual rows are skipped; a single plain two-table `a RIGHT JOIN b` may be normalized to `b LEFT JOIN a`.
  Longer INNER/LEFT/RIGHT chains preserve each original ON scope and outer-row semantics.
  Uncorrelated derived SELECT sources, including aliases, grouping and set operations,
  are materialized as read-only sources; derived results cannot be UPDATE/DELETE targets.
  LATERAL DML sources remain explicitly unsupported.
  Multiple-target assignments read the original joined row, giving deterministic simultaneous assignment semantics. MySQL does not guarantee assignment order for multiple-table UPDATE; do not rely on its observed table or assignment order.
- **DELETE in both forms**: `DELETE t1,t2 FROM refs` and `DELETE FROM t1,t2 USING refs` are both supported; the `tbl_name.*` target suffix; per-table `PARTITION(...)` pruning.
- **`UPDATE LOW_PRIORITY [IGNORE]`**: ✅ IGNORE downgrades supported data/constraint errors to warnings. Coercible values are adjusted; division by zero (1365) and a multirow scalar subquery (1242) produce NULL at the expression boundary, followed by ordinary destination coercion. Unique-key (1062), FK (1452·1451), and CHECK (3819) violations skip the affected row. Syntax, wrong value count (1136), lock, and transaction errors remain errors. INSERT IGNORE uses the same expression recovery rules. Row-valued subqueries retain their width and NULL-safe comparison semantics. Errors raised by trigger bodies remain errors.
- **True no-op detection for UPDATE**: column-wise post-coercion comparison; no-op rows write nothing to heap/undo/binlog and do not refresh `ON UPDATE CURRENT_TIMESTAMP`.
- **`CLIENT_IGNORE_SPACE`** enables the session's `IGNORE_SPACE` mode at login and on change-user. Reset connection restores the global SQL mode.
- **`CLIENT_FOUND_ROWS`**: the OK packet returns matched/changed per the bit + `Rows matched: N Changed: M Warnings: W`.
  Diagnostic statements such as SHOW WARNINGS and SHOW ERRORS preserve the preceding SELECT's FOUND_ROWS() value.
- **CTE-driven DML**, **`SELECT ... INTO @var`**, **`DO expr`**: ✅
- ➕ **`INSERT / UPDATE / DELETE ... RETURNING`**: a PostgreSQL 18-style extension returning NEW/NEW/OLD respectively by default, with explicit `OLD`/`NEW` references and `WITH (OLD AS ..., NEW AS ...)` aliases. Supports plain, ODKU, single-target JOIN DML, prepared statements, and updatable views; UPDATE/DELETE RETURNING that genuinely modifies multiple target tables returns 1235.
- ➕ **[SQL ROWID](rowid.md)**: a read-only, table-scoped `BIGINT UNSIGNED` heap address with stable partition-leaf tags. Explicit projection, direct equality/IN access, DML predicates, and RETURNING are supported. Real `rowid` columns take precedence; addresses may be reused after deletion or physical DDL.
- ❌ **`HANDLER`**: explicitly 1235.

---

## 4. Queries (SELECT) and Transactions

### SELECT Capabilities

| Feature | Status |
|---|---|
| JOIN (INNER / LEFT / RIGHT / CROSS / USING / NATURAL) | ✅ |
| `FULL [OUTER] JOIN` | ➕ MySQL 8.0 lacks this syntax; NULL padding for unmatched rows on both sides is supported, combinable with Hash Join and CTEs |
| `JOIN LATERAL (SELECT ...)` | ✅/◑; correlated derived tables, per-group TopN, and set-operation sources are supported; supported shapes have explicit restrictions |
| Shared table aliases | A base table and a derived table can share a qualifier. References bind by column name within the visible join scope. Ambiguous references return 1052. Duplicate aliases within the same schema or between derived tables return 1066. |
| Subqueries + decorrelation | ✅ |
| `UNION` / `INTERSECT` / `EXCEPT` [ALL] | ✅ |
| `MINUS` [ALL] | ➕ set-difference extension, synonymous with `EXCEPT` |
| `SELECT STRAIGHT_JOIN` / `STRAIGHT_JOIN` join operator | ✅ constrains join order per query block or join edge; supports `ON`, `USING`, and multi-table DML; result row order not guaranteed |
| CTE + `RECURSIVE` | ✅ |
| `GROUP BY ... WITH ROLLUP` | ✅ |
| `ROLLUP(...)` / `CUBE(...)` / `GROUPING SETS (…)` | ➕ wodenbase extensions |
| Row constructor comparisons, `IN (ROW(...))` | ✅ |
| `JSON_TABLE` implicit lateral | ✅/◑ |
| `generate_series(start, stop [, step])` | ➕ wodenbase extension; integer/exact decimal/temporal families, scalar-subquery arguments, lateral INNER/CROSS/LEFT joins, and `WITH ORDINALITY`; see [boundaries](generate-series.md) |
| Window functions + ROWS/RANGE frames | ✅/◑; including exact numeric and temporal INTERVAL bounds and prepared frame rebinding |
| Window frame `GROUPS` / `EXCLUDE` | ➕ wodenbase extensions |
| `FOR UPDATE` / `FOR SHARE [NOWAIT\|SKIP LOCKED]` | ✅; `OF` alias lists and multiple clauses support per-source lock modes and NOWAIT/SKIP LOCKED; supported NATURAL/USING and window queries retain base row identity. See [locking reads](mvcc-and-locking.md#locking-reads-wait-strategies-and-deadlocks) for lock scope and restrictions |
| `SELECT ... INTO OUTFILE` / `INTO DUMPFILE` | ✅ |

Correlated numeric and temporal values retain their declared types while remaining
eligible for safe index equality/range bounds. With a suitable composite index,
LATERAL per-group TopN can use an equality prefix followed by ordered index access.
Lossy numeric conversions and collation-dependent string bindings retain conservative
access paths; index use is not guaranteed for every correlated comparison.
TIMESTAMP comparisons against local wall times retain scan evaluation in named/system
time zones, where daylight-saving transitions can break a single UTC index bound.

Eligible single-table LATERAL bodies reuse a parameterized compiled plan within
one statement, rebinding correlated integer columns for each outer row. Direct
comparisons between identical declared integer domains can retain deferred index
bounds, including NULL bindings and unsigned values. Other correlated domains,
preflight-only sources, locking reads, and nested-query shapes retain the general
per-row path. Plans and results are not shared across statement invocations.

A FULL JOIN with an independent LATERAL SELECT on the right can run as an
ordinary FULL JOIN. A dependent right side cannot supply independent unmatched
rows and returns 1235. For INNER and LEFT LATERAL joins, an empty left input
binds result metadata without evaluating the body.

Static EXPLAIN (traditional, TREE and JSON) describes LATERAL derived joins as
structural dependent blocks. Inner access paths are chosen during execution,
so these blocks do not advertise a fixed index or row estimate.
Direct EXPLAIN ANALYZE reports actual bindings and expansion counts for
[dependent series](generate-series.md) and eligible single INNER, CROSS or
LEFT LATERAL SELECT joins over a base table. The derived body may read one
base table or have no FROM. TREE and JSON report loops, rows consumed before
ON filtering and maximum rows per binding. An empty outer input has zero
loops. Complex sources, nested queries, locking reads and unsupported
expressions retain the static EXPLAIN path and return 1235 for ANALYZE.
LATERAL inside materialized CTE definitions continues to use the CTE ANALYZE path.

Aggregates inside correlated scalar subqueries belong to the enclosing block
when their arguments bind entirely there. The inner `FROM`, filter and
`LIMIT` still determine whether the scalar subquery returns zero, one or
multiple rows. For an empty outer implicit group, wodenbase consistently returns
zero for an outer-owned `COUNT`; MySQL 8.0.46 returns `NULL` in some such
subquery placements.

**Compiled SELECT fast paths**: cover
projection-only point lookups, index range/multi lookups, fused
scan-filter-project-limit, ordered index scans, and a bounded range visitor
for `COUNT/SUM/AVG/MIN/MAX ... WHERE key BETWEEN ? AND ?`. Cross-index OR/AND
supports MySQL-style Index Merge union, sort-union, intersection, and
union-of-intersections; the four `optimizer_switch` toggles and the
`INDEX_MERGE`/`NO_INDEX_MERGE` hints are all part of plan-cache semantics.
When a query does not match a proven shape, execution falls back to the
general physical plan before consuming input; prepared and text execution can
reuse the same compiled memo. See [query execution](optimizer-and-operators.md#execution-modes-and-resource-limits) for the full
execution contract.

The bounds, NULL/step semantics, and currently unsupported shapes of
`generate_series` are documented in
[`generate-series.md`](generate-series.md).

### Window Function Boundaries

Window ordering and peer grouping follow the expression collation; integer/DECIMAL
RANGE uses exact comparison, and temporal RANGE supports calendar INTERVALs
(including month-end handling). Ranking functions, LAG/LEAD, and aggregates run
under their respective frame rules; `SELECT DISTINCT` deduplicates after window
results are produced, then LIMIT applies. Windows may appear in projection
expressions or serve only ORDER BY, and combine with CTEs/derived tables, joins,
and set operations. Fixed-width columnar paths, shared sorts, parallel partition
sorts, and low-budget spills are supported; actual routing depends on
data types, frames, and function shapes.

`GROUPS` / `EXCLUDE` and constant-foldable parameter expressions (for example
`NTILE(2+1)`) are wodenbase capabilities beyond MySQL 8.0. Value navigation with `IGNORE NULLS` and single-argument `DISTINCT` on COUNT, SUM, AVG, MIN and MAX are also extensions. Windows cannot be
used in prohibited contexts such as WHERE/HAVING or generated columns.
For MySQL's restrictions on window frames/parameters see
[Window Function Restrictions](https://dev.mysql.com/doc/refman/8.0/en/window-function-restrictions.html);
for wodenbase-specific behavior, see [Window Functions](function/aggregate-window/README.md).

### SELECT INTO OUTFILE / DUMPFILE

**✅ MySQL 8.0 server-side file export.**

- All three `INTO` positions are supported — after the select list, before the locking clause, and at the end of the statement — together with CTEs, `TABLE`, VALUES-derived tables, UNION, and prepared statements; the legacy position after the select list produces deprecation warning 1287.
- `OUTFILE` supports `CHARACTER SET`, `FIELDS|COLUMNS TERMINATED/ENCLOSED/ESCAPED`, `LINES STARTING/TERMINATED`, multibyte delimiters, empty escape, fixed-row, NULL/NUL, and binary BLOBs. Its FIELDS options accept the same unordered, nonrepeating forms as LOAD DATA; `DUMPFILE` concatenates single-row fields directly, writing one NUL for NULL.
- Files are created by the server using atomic `create_new` with mode `0640` and never overwrite an existing file (1086); query/cancellation/disk errors keep the partially written file. A bare file name goes into the current schema directory; a relative path with directories resolves against the data directory.
- Both the SELECT and global FILE privileges are validated before file creation; after canonicalizing the parent directory, the `secure_file_priv` empty/directory/NULL policy is enforced, blocking `..` and symlink escapes. `character_set_filesystem` controls the file-name byte encoding.
- Both ordinary and streaming SELECTs write directly to the cursor without passing through the client result set and without full materialization; on success, OK-packet affected rows and `ROW_COUNT()` both equal the exported row count.
- `select_into_buffer_size` (default 131072, 8192–2147479552, 4096-aligned), `select_into_disk_sync` (default OFF), and `select_into_disk_sync_delay` (0–31536000ms) support GLOBAL/SESSION and same-name `SET_VAR(...)` statement-level overrides. The writer buffer is charged to the unified governor's `StorageScratch` by actual capacity and returns to baseline after drop.

### Isolation Levels and Transactions

`SET [GLOBAL | SESSION | LOCAL] TRANSACTION ISOLATION LEVEL` accepts both
space-separated and hyphenated level names: `READ UNCOMMITTED` / `READ-UNCOMMITTED`,
`READ COMMITTED` / `READ-COMMITTED`, and `REPEATABLE READ` / `REPEATABLE-READ`.
Names are case-insensitive; `SERIALIZABLE` is also supported. Hyphenated names in
this statement are a wodenbase extension. `transaction_isolation` assignments also
accept both formats, while variable reads return the canonical hyphenated name.

| Level | Status |
|---|---|
| READ COMMITTED (default) | ◑: statement-level consistent reads; native heap/MVCC and row locks, with no promise of InnoDB's lock layout |
| READ UNCOMMITTED | ◑: dirty reads allowed; native transaction/lock implementation |
| REPEATABLE READ | ◑: consistent reads use a fixed snapshot, without InnoDB gap/next-key locks |
| SERIALIZABLE | ◑: uses table-level shared locks to restrict concurrent writes; granularity differs from InnoDB range locks |

- `innodb_deadlock_detect` is a dynamic GLOBAL boolean (default `ON`), with
  `wb_deadlock_detect` as an alias. Both names control transaction row,
  table, and unique-key deadlock detection and support persistence. Turning
  detection off leaves lock waits subject to timeout/cancellation; MDL
  deadlock detection remains independent. See
  [MVCC and locking](mvcc-and-locking.md#locking-reads-wait-strategies-and-deadlocks).

> **Important design decision**: wodenbase's RR consistent reads use snapshot
> isolation. Omitting InnoDB-style gap/next-key locks is intentional: range locks
> can block concurrent inserts, increase contention, and introduce deadlock
> patterns involving range locks and inserts. wodenbase favors MVCC snapshots plus
> heap-row and unique-key locks to avoid that overhead and improve concurrency;
> other lock conflicts can still cause deadlocks. Repeated consistent reads
> within a fixed snapshot do not see rows
> inserted later, but locking reads/writes do not establish InnoDB
> gap/next-key/predicate locks, so RR range locking cannot be relied upon to
> stop other transactions from inserting. For "no-insert-in-range" semantics,
> use SERIALIZABLE (table-level S locks). See [MVCC and locking](mvcc-and-locking.md#snapshot-lifecycle-and-isolation-levels)
> for the design and semantic boundaries.
> MySQL's default isolation level is RR; for its exact locking semantics see
> [InnoDB Transaction Isolation Levels](https://dev.mysql.com/doc/refman/8.0/en/innodb-transaction-isolation-levels.html).

- **XA 2PC**: ✅ cross-session + crash recovery (❌ XA JOIN/RESUME/SUSPEND not supported).
- XA ACTIVE permits branch SQL while IDLE rejects ordinary queries; XID uniqueness covers ACTIVE/IDLE/
  PREPARED, and only one of racing terminations succeeds. Disconnects roll back unprepared branches, while prepared branches are retained for
  cross-session completion; under Strict, terminal states of empty/read-only prepared branches are likewise persisted, and recovery retains no locks of already-terminated
  branches. wodenbase allows rolling back this session's ACTIVE branch directly — a compatibility difference.
- `SET TRANSACTION` without SESSION/GLOBAL affects only the next transaction, including autocommit
  reads, and restores the session default afterwards; READ ONLY allows FOR SHARE and rejects FOR UPDATE and persistent-table writes.
  Historical validation of transaction/XA boundaries is archived in the project's engineering records.
- **SAVEPOINT**, **`LOCK TABLES`**: ✅. Savepoints also operate inside ACTIVE XA branches;
  IDLE branches reject savepoint operations.
- Transaction statements such as BEGIN, SAVEPOINT, and XA RECOVER can be prepared in wodenbase.
  This intentionally extends the set accepted by MySQL's prepared-statement protocol.
- DDL rejected during pre-execution validation does not commit the user's existing transaction.
  Successful implicit-commit statements retain their documented transaction boundaries.
- Mixed SET statements validate system-variable assignments before applying them. Their expressions
  therefore observe the pre-application state, including when autocommit is among the assignments;
  this avoids partial system-variable changes on validation failure. A subquery evaluated by an
  autocommit SET does not leave its temporary transaction open when that SET disables autocommit.

### EXPLAIN

**◑/➕ `EXPLAIN FORMAT={TRADITIONAL|JSON|TREE} [ANALYZE]`, `EXPLAIN FOR CONNECTION`, `EXPLAIN TABLE t` (8.0.19+).** Supported formats and output differ from MySQL for some statements.

- `INSERT` / `REPLACE` / `UPDATE` / `DELETE` all support the three formats. TRADITIONAL
  keeps MySQL's 12-column metadata, unavailable fields for target tables return SQL `NULL`, and partition-pruning results
  go into `partitions`; TREE/JSON show the mutation root node and the real source/candidate access plans.
- Plain DML `EXPLAIN` performs only privilege, object, column, partition, and plan validation: it scans no data, allocates no
  AUTO_INCREMENT, runs no triggers/FK, and writes no WAL/binlog.
- ⚠️ **wodenbase extension: `EXPLAIN ANALYZE` for the four DML kinds writes real data.**
  Under autocommit it commits normally; inside an explicit transaction it stays uncommitted and honors `COMMIT`/`ROLLBACK`.
  Data, errors, triggers, FK, binlog, warnings, and affected rows are identical to executing the same DML directly
  and happen exactly once. Do not treat it as a side-effect-free plan preview.
- COM_STMT_PREPARE metadata is fixed: static TRADITIONAL 12 columns, ANALYZE
  TRADITIONAL 17 columns, TREE/JSON a single `EXPLAIN` text column.
- `ANALYZE FORMAT=TREE/JSON` carries real per-operator `actual time/rows/loops/IO`.
  TREE's first-row/completion times and rows are per-loop averages; JSON additionally carries cumulative values, query wall time,
  operator-self I/O, and unassigned I/O. CTEs, recursive CTEs, derived tables, windows, and parallel workers share
  the same statement collector; fused nodes report attribution explicitly instead of synthesizing statistics. TREE shows query-level block reads
  (including zeros) in a separate `Query I/O:` header line, and reads that cannot be attributed to a visible operator use the
  `unassigned_*` annotation. Non-zero node I/O is annotated `io_scope=operator_self` (itself) or
  `io_scope=operator_interval_inclusive` (execution interval, including children); statistics of inclusive nodes must not be
  added directly. `physical_reads` / `cache_reads` are buffer-pool misses / hits,
  not row counts or deduplicated page counts; missed reads may still hit the OS cache. The hit ratio is
  `cache_reads / (cache_reads + physical_reads)`; JSON preserves structured query- and node-level statistics.
- `select_type` covers `DEPENDENT SUBQUERY` / `MATERIALIZED` / `UNCACHEABLE SUBQUERY`.
- `FORMAT=JSON`'s `cost_info` includes `query_cost` / `read_cost` / `eval_cost` / `prefix_cost` / `data_read_per_join`.
- JSON preserves wodenbase's physical operator tree, including projection,
  exchange, pipeline and memory information. It is not a drop-in implementation
  of MySQL's JSON plan schema; consumers must traverse operator inputs instead
  of assuming a table is directly under `query_block.table`.
- Hash-join probe tables are marked `Using join buffer (hash join)`.
  The plan flag `partition_wise` indicates eligibility. When the row executor
  pairs physical partitions, EXPLAIN ANALYZE reports `actual_leaf_pairs` for
  the measured hash join. Tuple key order matters for partition routing.
- Hash Join text equality keys are encoded with the common collation resolved from both side expressions; explicit
  `utf8mb4_bin` stays case/accent sensitive, and the NULL-safe bit of `<=>` enters the key specification.
  Under low memory it runs Grace spill and recursive repartitioning; hot keys use a bounded chunked
  Hash Join after depth exhaustion instead of silently falling back to a general NLJ. Related runtime metrics are
  exposed by `information_schema.WB_ENGINE_STATUS`. The cumulative counters
  `hash_join_spill_bytes` and `hash_join_spill_read_bytes` include row and
  vector partition I/O. Repeated hot-partition reads count each pass. The
  vector replay counters exclude downstream output spools. EXPLAIN ANALYZE
  reports partition writes and reads as `spill_bytes` and `spill_bytes_read`
  on executing vector hash joins.
- ➕ The `TRADITIONAL`/`JSON` combinations for `ANALYZE` and ANALYZE over all DML are a deliberate wodenbase
  superset; MySQL 8.0's ANALYZE surface is narrower.

Query hints (`/*+ ... */` and table-level `USE/FORCE/IGNORE INDEX`) are covered in [docs/hints.md](hints.md).

---

## 5. SET and System Variables

**✅/◑ Common SET surface.**

- `SET [GLOBAL|SESSION|PERSIST|PERSIST_ONLY] var=val`, the `@@persist.x` / `@@persist_only.x` prefixes.
- `RESET PERSIST [IF EXISTS] [var]` + atomic JSON persistence at `<data_dir>/system/mysqld-auto.cnf` + startup `apply_persisted_on_startup` + `performance_schema.persisted_variables`.
- `SET TRANSACTION` (READ ONLY/WRITE + comma chaining), the `SET CHARACTER SET / CHARSET` alias, `SET ROLE ALL EXCEPT (...)`, `SET PASSWORD … REPLACE/RETAIN CURRENT PASSWORD`.
- `SET var = DEFAULT` truly resets; multi-assignment of system variables is atomic (all validations pass before applying), and user variables become visible left to right.
- `sql_log_bin` genuinely gates binlog through a per-statement thread-local guard; toggling it inside the same multi-statement `COM_QUERY` takes effect immediately for subsequent sub-statements.
- `information_schema_stats_expiry` supports GLOBAL/SESSION, connection inheritance, DEFAULT, SHOW/@@, and persisted configuration; default 86400 seconds, range 0–31536000. wodenbase's information-schema statistics read storage-engine metadata directly on every access without extra caching, so `0` guarantees direct reads and positive values never delay refresh; statistics may still be engine estimates. Out-of-range values return 1231 per wodenbase's unified integer-variable rules rather than MySQL's truncate-and-warn behavior.
- `show_gipk_in_create_table_and_information_schema` is a GLOBAL/SESSION boolean compatible with the default ON, supporting SET, DEFAULT, SHOW/@@, new-connection inheritance, and persisted configuration. wodenbase currently generates no GIPK automatically and does not support `sql_generate_invisible_primary_key`; switching to OFF does not hide user-defined primary keys or INVISIBLE columns, including a column named `my_row_id`.
- `windowing_use_high_precision` is a dynamic GLOBAL/SESSION boolean that defaults to ON. With OFF, eligible moving frames use inverse aggregation for floating-point `SUM` and `AVG`, variance and standard deviation. Removing outgoing values saves work on wide frames but can lose precision through cancellation. Exact numeric sums and averages keep their existing arithmetic. Use [`SET_VAR`](hints.md#72-set_varnamevalue) to override the setting for one SELECT.
- The plan-cache key includes an sql_mode fingerprint.
- **Configured values vs. actual resource budgets**: some MySQL allocator/buffer tuning items (such as
  `query_alloc_block_size`, `transaction_prealloc_size`, `sort_buffer_size`,
  `join_buffer_size`) are advisory settings that are accepted and echoed; they do not imply
  InnoDB/MySQL allocation behavior. Effective memory limits and spills are governed by the wodenbase governor, query budget, and the corresponding operators,
  so a successful SET must not be read as an identical physical effect.
- `explicit_defaults_for_timestamp` defaults to ON; GLOBAL/SESSION can switch it OFF, applying the legacy implicit DEFAULT/ON UPDATE rules for the first TIMESTAMP to tables created afterwards, and explicit NULL writes are handled per that session mode as well.
- ❌ `SET RESOURCE GROUP` explicitly returns 1235; no resource group is registered or bound.
- ❌ PG-style `SET TIME ZONE` is rejected with a hint toward the MySQL spelling.
- `init_connect` supports a dynamic GLOBAL string, startup configuration, and persistence; new logins run multiple SQL statements in order under the user's privileges and discard result sets, while administrators (`CONNECTION_ADMIN` / `SUPER`) and password-expired accounts are skipped. On failure the first command returns 1184, after which the connection is closed and uncommitted transactions cleaned up; RESET_CONNECTION/CHANGE_USER do not rerun it. SQL capabilities reuse the ordinary executor — see [startup configuration](configuration.md).
- ❌ `lower_case_table_names` is fixed read-only at `1`; `0` / `2` are not supported.
  For portable Prisma migrations to Linux MySQL mode 0, use explicit lowercase
  physical names (for example, `@@map("item")`) from the initial migration.
  For mixed-case models without `@@map`, generate **all** migrations with
  `prisma migrate dev` on an isolated case-sensitive MySQL development database
  and use a matching shadow database. Run `prisma migrate deploy` with those
  same files on both systems. Keep names unique after case folding and check
  that each ALTER and foreign key uses the original spelling. Introspection
  on wodenbase reports lowercase physical names. Do not mix generators with
  different naming policies in one history.

  With Prisma 6.19, another option is to generate reviewed SQL from schema
  files. Use the current schema for the initial migration and retain its exact
  version for the next diff. Save each SQL output as a separate migration,
  then use `prisma migrate deploy` on both databases.

  ```bash
  npx prisma migrate diff --from-empty --to-schema-datamodel initial.prisma --script
  npx prisma migrate diff --from-schema-datamodel initial.prisma --to-schema-datamodel schema.prisma --script
  ```

  Schema diffs do not inspect live databases for drift or include objects
  absent from the Prisma schema. Review the generated SQL and test replay.
  A migration naming `item` cannot target a distinct case-sensitive `Item` table.
  Existing histories can add a separate name-normalization migration, ordered
  before the unapplied additive migration: `RENAME TABLE Item TO tmp_item,
  tmp_item TO item` works with both naming policies. Keep applied migration
  contents/checksums unchanged and update the Prisma mapping. If the failed
  migration changed no schema, mark only that failed migration rolled back
  before retrying deployment. Verify shadow replay, foreign keys and retained
  data; the server does not rewrite migration history.
- Unknown variables return 1193 by default (an explicit `WB_SYSVAR_UNKNOWN=warn` enables the compatibility warning mode); `SET STATEMENT FOR` is supported.

### Privilege Gating

- All `SET GLOBAL` / `PERSIST` writes require the real `SYSTEM_VARIABLES_ADMIN` privilege bit (including role closure + SUPER implication); `PERSIST_ONLY` additionally requires `PERSIST_RO_VARIABLES_ADMIN`.
- `mandatory_roles` / `activate_all_roles_on_login` / `default_password_lifetime` are real sysvars.

### validate_password Component

➕/✅ opt-in via `INSTALL COMPONENT 'file://component_validate_password'` (off by default, aligned with MySQL; unknown components report 3529). Once enabled, plaintext passwords in CREATE/ALTER USER and SET PASSWORD are policy-checked (LOW/MEDIUM/STRONG); weak passwords report 1819.

Separately, `authentication_policy` is a compatibility setting. Assignments
validate the format (1231 on invalid input) and warn with 1287 because
wodenbase authenticates with a single factor.

Component installation survives restart and is visible in `mysql.component`.
`STRONG` currently applies the same composition checks as `MEDIUM`.
Dictionary files are unsupported. Setting a nonempty
`validate_password.dictionary_file` returns a clear unsupported-feature error.
Password rotation preserves a failed-login temporary lock; use
`ALTER USER ... ACCOUNT UNLOCK` to clear it explicitly.

---

## 6. Built-in Function Library

**Common functions are implemented; the number of registrations does not imply
compatibility for every input shape.** Category overview
(concrete function names in [§6.1](#61-function-inventory)):

| Category | Coverage |
|---|---|
| Strings | Full common set, collation-aware case handling |
| Math | Common math functions; exact fixed-point arithmetic with half-away rounding |
| Prime arithmetic (wodenbase extension) | `IS_PRIME`, `PRIME`, `PRIME_FACTORS`; arbitrary-precision inputs with resource limits, probable-prime semantics above `u64`, and stable scalar metadata; see [Prime functions](prime-functions.md) |
| Date and time | fsp 0-6 included; named-time-zone `CONVERT_TZ` (uses host zoneinfo); `WEEK` modes 0-7 + `default_week_format` |
| XML | `EXTRACTVALUE` / `UPDATEXML`, MySQL XPath dialect, variables, collations and diagnostics; see [XML functions](xml-functions.md) |
| JSON | 28+ (including `JSON_SCHEMA_VALID` / `JSON_SCHEMA_VALIDATION_REPORT`); binary JSONB storage |
| GIS | ◑ 111 official entry points registered; core constructors, accessors, measurements, predicates, aggregates, and spatial indexes work, but full compatibility acceptance has not been reached |
| Vector | L2/COSINE/DOT distances + `VECTOR_NORM`/`L2_NORMALIZE`/`SUBVECTOR`/`MAX_INNER_PRODUCT_DISTANCE` |
| Regex | `REGEXP_*`, linked to MySQL collations |
| Crypto/hash | AES mode matrix `aes-{128,192,256}-{ecb,cbc,cfb1,cfb8,cfb128,ofb,ctr}`; CTR is a wodenbase extension; SHA, CRC, UUID, INET; [SM2/SM3/SM4 SQL extensions](shangmi-functions.md), including SM4-GCM |
| Locks | The `GET_LOCK` family |
| Aggregates | Common numeric/string/bit/JSON aggregates; grouped and windowed `ST_COLLECT`; eligible aggregates support `OVER()` — see §4 for window limitations |
| Misc | `COERCIBILITY`, multi-locale `FORMAT(N,D,locale)`, MySQL-compatible `RAND(seed)` sequences, `GTID_SUBSET`/`GTID_SUBTRACT`, unary `BINARY`, `DEFAULT(col)`, `CAST AS YEAR\|REAL\|NCHAR`, `ICU_VERSION` |

> **Expression execution**: expressions without compiled support use scalar
> evaluation with the same SQL semantics.

### 6.1 Function Inventory

The following function names are available in wodenbase. See the individual function
pages for supported arguments, return types, and limitations.

**XML**
`EXTRACTVALUE` `UPDATEXML` — see [XML functions](xml-functions.md).

**Strings**
`ASCII` `BIN` `BIT_LENGTH` `CHAR` `CHAR_LENGTH`/`CHARACTER_LENGTH` `CONCAT` `CONCAT_WS` `CONV` `ELT` `EXPORT_SET` `FIELD` `FIND_IN_SET` `FORMAT` `HEX` `INSERT` `INSTR` `LCASE`/`LOWER` `LEFT` `LENGTH` `LOAD_FILE` `LOCATE` `LPAD` `LTRIM` `MAKE_SET` `MID` `OCT` `OCTET_LENGTH` `ORD` `POSITION` `QUOTE` `QUOTE_IDENTIFIER` `REPEAT` `REPLACE` `REVERSE` `RIGHT` `RPAD` `RTRIM` `SOUNDEX` `SPACE` `STRCMP` `SUBSTR`/`SUBSTRING` `SUBSTRING_INDEX` `TRIM` `UCASE`/`UPPER` `UNHEX` `WEIGHT_STRING` `TO_BASE64` `FROM_BASE64` `REGEXP_LIKE` `REGEXP_INSTR` `REGEXP_REPLACE` `REGEXP_SUBSTR` `CHARSET` `COLLATION` `COERCIBILITY`

The LIKE ESCAPE may be a literal, placeholder, or scalar expression; single-character
validation happens at execution time and charset/collation semantics are preserved.
Regular expressions use a linear-time engine. Backreferences, lookaround,
`\Q...\E`, `\Z`, `\h`, `\H`, and `\V` are not
supported and return explicit errors. Legacy `[[:<:]]` / `[[:>:]]` boundary
classes are rejected rather than interpreted as ordinary characters. `\v` matches ICU's seven vertical whitespace characters; using that class as a range endpoint
is rejected explicitly. Patterns
are limited to 8192 bytes and compilation/search memory is governed.

Stored-routine LIMIT clauses currently accept literals and prepared parameters;
local variable LIMIT bounds return an explicit unsupported-feature error.
Stored functions may share a name with a built-in; use a schema-qualified name
to select the stored function, while an unqualified call selects the built-in.
`lc_time_names` currently supports en_US, de_DE, fr_FR, es_ES, it_IT, pt_BR,
zh_CN, ja_JP and ko_KR; other locales return an explicit error.
ALLOW_INVALID_DATES permits storing invalid date components. Calendar arithmetic
on a nonexistent date returns NULL with a conversion warning, rather than
normalizing it into another month or propagating an invalid calendar result.

Typed CTE column declarations are rejected; use CAST in the anchor query to
control the recursive result type and width.

`REGEXP NULL` returns NULL. `NAME_CONST` accepts only the literal forms MySQL
allows; complex expressions return 1210.

#### `LOAD_FILE()` Server-Local File Reads

`LOAD_FILE(file_name)` reads files on the **wodenbase server host** per MySQL 8.0.46
semantics and returns a nullable `BLOB` (`binary` charset/collation). It requires
the current effective account or an activated role to hold the global `FILE`
privilege; `SQL SECURITY DEFINER` stored routines use the already-switched definer
security context. Missing privileges, a `NULL` argument, a nonexistent path,
ordinary I/O failures, and `secure_file_priv` prohibitions all return `NULL`;
directories, FIFOs, devices, and other non-regular files also return `NULL`,
checked before opening to avoid blocking. Relative paths resolve against the
wodenbase data directory, and the file name is encoded by `character_set_filesystem`.

Unlike MySQL's startup-only setting, wodenbase permits system-variable administrators
to change `secure_file_priv` at runtime. The global `FILE` privilege remains an
independent requirement for file access; changing this policy grants no `FILE`
privilege. The default `NULL` disables server-local file access.

`secure_file_priv=''` allows any location, a directory value allows only
canonical targets inside that directory, and `NULL` forbids reads; the
component-level prefix check blocks both `..` and symlinks escaping the
directory. Files exactly `max_allowed_packet` in size are readable; larger ones
return `NULL` and produce warning 1301. The implementation first intercepts
already-oversized files via metadata, then reads with bounded fixed stack
chunks, so a file that grows during the read cannot trigger unbounded
allocation.

The file result buffer counts toward the query's memory budget; insufficient
required memory returns 1037/HY001. Buffers are released when evaluation finishes,
including NULL, warning, and error results. `LOAD_FILE` is evaluated at execution
time without constant folding or result caching; queries using it execute
serially. Persistent expressions, including generated columns, functional
indexes, CHECK constraints, and defaults, reject it, so DDL does not read files.
Prepared executions re-read the file and recheck privileges and path restrictions.

**Math**
`ABS` `ACOS` `ASIN` `ATAN` `ATAN2` `BIT_COUNT` `CEIL`/`CEILING` `COS` `COT` `CRC32` `DEGREES` `DIV` `EXP` `FLOOR` `LN` `LOG` `LOG10` `LOG2` `MOD` `PI` `POW`/`POWER` `RADIANS` `RAND` `ROUND` `SIGN` `SIN` `SQRT` `TAN` `TRUNCATE`

Integer, floating-point, and DECIMAL overflows uniformly return 1690/22003. The
binding-time result type, rounding, scaling, and `+ - * / MOD` of DECIMAL are
consistent across execution modes; exact arithmetic uses
`i32(P≤9) / i64(P≤18) / i128(P≤38) / BigInt(P≤65)`, and checked overflow only
promotes — never falls back to `f64`. Wide values carry an explicit binary tag
in rows, vectors, aggregates, spills, undo, and B-trees, and the canonical hash
strips trailing zeros, so `1.0 = 1.00` with identical hashes. Results honor the
maximum 65-digit precision and 30-digit scale;
inputs and intermediates materialize at most 130 digits; `DOUBLE` to
`SIGNED`/`UNSIGNED` checks the half-open target interval before conversion.
Unary minus preserves the UNSIGNED type origin, so an unsigned column crossing
the signed domain reports 1690 while an exact numeric literal of the same shape
can still promote to DECIMAL. FLOAT operands of `DIV` are promoted to DOUBLE
before decimal conversion, preserving the stored binary32 value on either side
of the division. `DIV` rejects Geometry/Vector operands at binding
time and returns 1210 instead of evaluating an invalid structural value first
and reporting a secondary error. These semantics apply in all three
vectorization modes: `off|on|auto`.

**Date and Time** (including named time zones and localized date names)
`ADDDATE` `ADDTIME` `CONVERT_TZ` `CURDATE` `CURRENT_DATE` `CURRENT_TIME` `CURRENT_TIMESTAMP` `CURTIME` `DATE` `DATEDIFF` `DATE_ADD` `DATE_FORMAT` `DATE_SUB` `DAY` `DAYNAME` `DAYOFMONTH` `DAYOFWEEK` `DAYOFYEAR` `EXTRACT` `FROM_DAYS` `FROM_UNIXTIME` `GET_FORMAT` `HOUR` `LAST_DAY` `LOCALTIME` `LOCALTIMESTAMP` `MAKEDATE` `MAKETIME` `MICROSECOND` `MINUTE` `MONTH` `MONTHNAME` `NOW` `PERIOD_ADD` `PERIOD_DIFF` `QUARTER` `SECOND` `SEC_TO_TIME` `STR_TO_DATE` `SUBDATE` `SUBTIME` `SYSDATE` `TIME` `TIMEDIFF` `TIMESTAMP` `TIMESTAMPADD` `TIMESTAMPDIFF` `TIME_FORMAT` `TIME_TO_SEC` `TO_DAYS` `TO_SECONDS` `UNIX_TIMESTAMP` `UTC_DATE` `UTC_TIME` `UTC_TIMESTAMP` `WEEK` `WEEKDAY` `WEEKOFYEAR` `YEAR` `YEARWEEK`

`TIMESTAMP` columns convert session wall-clock time to a UTC instant on write
and convert back using the current session `time_zone` on read; `DATETIME`
always keeps timezone-less wall-clock time. Supported are `SYSTEM`, MySQL-legal
fixed offsets, and IANA named time zones from the host zoneinfo (including DST
and TZif future recurrence rules). Ambiguous wall times during a DST fall-back resolve to the earlier UTC instant; skipped wall times during a spring-forward clamp to the transition boundary. This deterministic fold policy applies to both named zones and `SYSTEM`; MySQL's `SYSTEM` conversion can instead select the later instant even when its named-zone conversion selects the earlier one on the same host. wodenbase deliberately keeps an extended time
range: nonzero `TIMESTAMP` values span `1970-01-01 00:00:01` through
`9999-12-31 23:59:59.999999` UTC, with fractional precision 0–6. Assignment
checks the rounded session wall time and its UTC instant; zero values keep the
existing SQL-mode rules. A session time zone that would display year 10000
reports a clear error instead of clamping the year. `UNIX_TIMESTAMP`,
`FROM_UNIXTIME`, `CONVERT_TZ`, and `SET timestamp` also support the extended
future range. Exact decimal Unix seconds preserve microseconds; FLOAT/DOUBLE
and the floating-point `SET timestamp` override retain their numeric precision
limits. Heap, WAL recovery, and wodenbase native physical replication preserve the
full range. The TIMESTAMP2
encoding in wodenbase binlogs uses **u32 Unix seconds**, covering the 1970–2106 wire
format range; values before 1970 or beyond the u32-second range report 1264
rather than silently wrapping; with `log_bin=ON` and `sql_log_bin=ON`, such
DML fails atomically. Use native WAL replication for the full TIMESTAMP range;
setting `sql_log_bin=OFF` also permits local extended-range writes, which are
absent from the MySQL binlog. Wire-format encodability does not mean the
target MySQL's TIMESTAMP column accepts the extended range; MySQL 8.0 columns
still stop at 2038 — see
[Date and Time Types](https://dev.mysql.com/doc/refman/8.0/en/datetime.html).

**JSON** (binary JSONB storage)
`JSON_ARRAY` `JSON_ARRAY_APPEND` `JSON_ARRAY_INSERT` `JSON_CONTAINS` `JSON_CONTAINS_PATH` `JSON_DEPTH` `JSON_EXTRACT` `JSON_INSERT` `JSON_KEYS` `JSON_LENGTH` `JSON_MERGE` `JSON_MERGE_PATCH` `JSON_MERGE_PRESERVE` `JSON_OBJECT` `JSON_OVERLAPS` `JSON_PRETTY` `JSON_QUOTE` `JSON_REMOVE` `JSON_REPLACE` `JSON_SCHEMA_VALID` `JSON_SCHEMA_VALIDATION_REPORT` `JSON_SEARCH` `JSON_SET` `JSON_STORAGE_FREE` `JSON_STORAGE_SIZE` `JSON_TYPE` `JSON_UNQUOTE` `JSON_VALID` `JSON_VALUE` (aggregates `JSON_ARRAYAGG` / `JSON_OBJECTAGG`)

JSON paths support the MySQL 8.0 array range; JSON_VALUE supports RETURNING and
ON EMPTY/ON ERROR; JSON_TABLE supports implicit lateral, FOR ORDINALITY, and
sibling NESTED PATH union; indexes support composite keys with one MVI part.
Row-based binlog uses `MYSQL_TYPE_JSON` binary JSON, and the replica receiver
supports `PARTIAL_JSON` JSON_DIFF.
See [JSON Functions](function/json/README.md) for supported arguments and limitations.

JSON_TYPE returns utf8mb4_bin text. A SQL string compared to a JSON column
is a JSON string scalar, including when the comparison supplies a join key.
JSON temporal scalars convert to zero with warning 3156 in DOUBLE arithmetic.
Strict writes reject that conversion. Unary minus uses the same conversion.

JSON numeric strings use their numeric prefix for CAST to DOUBLE/DECIMAL and
arithmetic; a discarded suffix reports 3156 and is rejected in strict DML.
DECIMAL casts preserve the prefix's exact digits. JSON_VALUE RETURNING remains
a strict conversion boundary and follows its ON ERROR clause for dirty strings.

JSON compatibility differences (deliberately retained): user variables keep the
JSON type instead of implicitly degrading to strings.
JSON_TABLE DEFAULT literals are validated when the default is used. An invalid
JSON default that is not reached does not reject an otherwise valid result;
reaching it returns 3141.
For example, after `SET @j=CAST('5' AS JSON)`, `@j='5'` returns 0 while
`(@j) MEMBER OF(CAST('[5]' AS JSON))` returns 1; both use consistent JSON typing
rules. Applications relying on MySQL's user-variable stringification must
convert explicitly.
Boolean contexts use JSON numeric coercion: JSON `false`, zero and nonnumeric
objects/arrays are false. This deliberately avoids MySQL's implicit comparison
that can treat JSON `false` as true. JSON-to-number comparisons retain JSON type
ordering; use an explicit numeric cast when numeric range semantics are wanted.
MEMBER OF distinguishes a JSON DATE from a JSON string with the same text,
consistently whether using a multi-valued index or a scan;
it does not follow MySQL's plan-dependent behavior where a DATE multi-valued
index conflates the two.
JSON integers beyond the unsigned 64-bit range retain exact decimal precision
through 65 digits and may report `JSON_TYPE=DECIMAL`, where MySQL uses DOUBLE.
Wider integers use a finite DOUBLE so JSON storage accounting and binary JSON
binlog encoding remain available. Non-finite numeric overflow is rejected.
MVI arrays reject JSON null, nested containers, and strings exceeding the index
CAST target length before publishing an index or row change; SQL NULL remains
an unindexed SQL value. Failed writes may consume
auto-increment reservations; sequence gaps do not imply committed rows.
Writing to JSON columns requires valid text, explicit JSON, or SQL NULL; numbers
and temporals should be explicitly `CAST(... AS JSON)`.

**GIS / `ST_*`**

The GIS inventory includes 111 MySQL function names and aliases plus
[`ST_DWithin`](function/spatial/st_dwithin.md), a wodenbase extension for
inclusive planar distance filters and joins. Additional [spatial extensions](function/spatial/README.md) include coverage, DE-9IM, WGS84 spheroid measurements, subdivision, repair, aggregates, two-dimensional EWKT/EWKB interchange, linear referencing and table functions for geometry expansion. wodenbase uses
the `SRID + WKB` storage/protocol format and supports column-level `SRID n`,
strict Geometry coercion, 5,152 SRS definitions, 47 unit definitions, the
`ST_Collect` aggregate, and persistent R-trees covered by WAL and physical
replication. Planar area, length, and distance use Rust geometry kernels.

`ST_Buffer_Strategy` returns MySQL-format 12-byte tokens. `ST_Buffer`,
`ST_Union`, `ST_Intersection`, `ST_Difference`, and `ST_SymDifference` are
available for [supported planar inputs](function/spatial/README.md#planar-constructive-functions). `ST_Area`,
`ST_Length`, and `ST_Distance` reject geographic SRS input with 3618.
`ST_Distance_Sphere` supports Point and MultiPoint inputs within its
documented SRID rules.

wodenbase also preserves typed empty LineString, Polygon, MultiPoint,
MultiLineString, and MultiPolygon values, including WKT/WKB round trips.
This is a deliberate extension beyond MySQL 8.0.46, which accepts only an
empty GeometryCollection. MultiPoint WKT uses the compact coordinate-list
spelling shown in [OGC Simple Feature Access](https://docs.ogc.org/is/05-126/05-126.pdf);
MySQL can read this spelling. Typed empty values require conversion before
export to MySQL.

SRS DDL and its dynamic privileges are unsupported. For `ST_Transform`,
the built-in nonidentity pair is EPSG:4326 and EPSG:3857 in either direction. Additional EPSG pairs require PROJ. [ST_Collect](function/aggregate-window/st_collect.md) supports
grouped and window aggregation with spatial DISTINCT. WKT/WKB constructors
and serializers support axis-order options.

For a single geometry, `ST_GeometryN(g,1)` returns the geometry and
`ST_NumGeometries(g)` returns 1 where MySQL returns NULL. The default
`ST_Distance_Sphere` radius is 6370986 metres even for geographic inputs.
`ST_HausdorffDistance` compares sampled vertices. Adding a vertex to an
otherwise identical line can change the result. Repeated interpolation
on a nonempty zero-length line returns one point for a fraction in (0, 1]. Planar operations have
function-specific limits. [Spatial functions](function/spatial/README.md)

**Vector**
`VECTOR` `VEC_DISTANCE` `DISTANCE` `COSINE_DISTANCE` `L2_DISTANCE` `INNER_PRODUCT` `DOT_PRODUCT` `MAX_INNER_PRODUCT_DISTANCE` `VECTOR_DIM` `VECTOR_NORM` `L2_NORMALIZE` `TO_VECTOR`/`STRING_TO_VECTOR` `FROM_VECTOR`/`VECTOR_TO_STRING` `SUBVECTOR`

`EUCLIDEAN_DISTANCE` is a metric alias accepted by `DISTANCE(a,b,'EUCLIDEAN_DISTANCE')`,
not a scalar function name. See [DISTANCE](function/vector/distance.md) for metric aliases and ordering semantics.

**Aggregates**
`SUM` `COUNT` `AVG` `MIN` `MAX` `GROUP_CONCAT` `STD` `STDDEV` `STDDEV_POP` `STDDEV_SAMP` `VAR_POP` `VAR_SAMP` `VARIANCE` `BIT_AND` `BIT_OR` `BIT_XOR` `JSON_ARRAYAGG` `JSON_OBJECTAGG` `GROUPING`

`ANY_VALUE(expr)` alone preserves the input row count. In a query with
grouping or aggregates, it permits an ungrouped column under
`ONLY_FULL_GROUP_BY`. The row supplying the value is unspecified.
See [ANY_VALUE](function/aggregate-window/any_value.md).

For integer and DECIMAL inputs, `AVG` finalizes at its declared input scale plus
`div_precision_increment`. A wider outer CAST pads that rounded result;
it does not expose MySQL's internal decimal guard digits. Parallel DOUBLE
SUM/AVG may differ in the lowest bits as input and partial-sum ordering
changes. DECIMAL aggregation remains exact.

`BIT_AND/OR/XOR` support both unsigned 64-bit numerics and binary-string
aggregates; binary inputs must share one length within the MySQL limit, and
violations return 3513/3514 respectively. Row-based and vectorized aggregates
share one state implementation.

**Windows**
`ROW_NUMBER` `RANK` `DENSE_RANK` `PERCENT_RANK` `CUME_DIST` `NTILE` `LAG` `LEAD` `FIRST_VALUE` `LAST_VALUE` `NTH_VALUE`

**Encryption / hashing / encoding / masking / keyring**
`MD5` `SHA`/`SHA1` `SHA2` `AES_ENCRYPT` `AES_DECRYPT` `RANDOM_BYTES` `COMPRESS` `UNCOMPRESS` `UNCOMPRESSED_LENGTH` `VALIDATE_PASSWORD_STRENGTH` `STATEMENT_DIGEST` `STATEMENT_DIGEST_TEXT`; masking `MASK_INNER` `MASK_OUTER` `MASK_PAN` `MASK_PAN_RELAXED` `MASK_SSN`; keyring `KEYRING_KEY_{FETCH,GENERATE,LENGTH,REMOVE,STORE,TYPE}`

Keyring SQL functions require global `EXECUTE`. Key identifiers are scoped to
`CURRENT_USER()`, including the effective definer inside stored programs; one
account cannot fetch or remove another account's key by guessing its name.

`STATEMENT_DIGEST`/`STATEMENT_DIGEST_TEXT` first validate that the input is a
single parseable SQL statement; illegal SQL and unsupported character sets
return the corresponding MySQL errors. They are volatile/restricted functions
that cannot be used in persistent expressions such as generated columns.

**Networking / UUID / locks / GTID / sequences / session / control flow**
- IP: `INET_ATON` `INET_NTOA` `INET6_ATON` `INET6_NTOA` `IS_IPV4` `IS_IPV4_COMPAT` `IS_IPV4_MAPPED` `IS_IPV6`
- UUID: `UUID` `UUID_SHORT` `UUID_TO_BIN` `BIN_TO_UUID` `IS_UUID`
- Locks: `GET_LOCK` `RELEASE_LOCK` `RELEASE_ALL_LOCKS` `IS_FREE_LOCK` `IS_USED_LOCK`
- GTID functions include `GTID_SUBSET`, `GTID_SUBTRACT` and [WAIT_FOR_EXECUTED_GTID_SET](function/information-system/wait_for_executed_gtid_set.md). [SOURCE_POS_WAIT](function/information-system/source_pos_wait.md) and its deprecated alias `MASTER_POS_WAIT` follow the SQL applier.
- Sequences: `NEXTVAL` `CURRVAL` `LASTVAL` `SETVAL`
- Session/info: `DATABASE`/`SCHEMA` `USER` `CURRENT_USER` `SESSION_USER` `SYSTEM_USER` `CURRENT_ROLE` `VERSION` `CONNECTION_ID` `LAST_INSERT_ID` `ROW_COUNT` `FOUND_ROWS` `BENCHMARK` `SLEEP` `ICU_VERSION` `NAME_CONST` `SYS_GET_CONFIG` `MYSQL_QUERY_ATTRIBUTE_STRING`
- perf_schema helpers: `PS_CURRENT_THREAD_ID` `PS_THREAD_ID` `FORMAT_BYTES` `FORMAT_PICO_TIME` `FORMAT_PATH` etc.
- Access-check helpers `CAN_ACCESS_{COLUMN,DATABASE,TABLE,USER,VIEW}` are recognized but unsupported (1235); they are not public privilege-query APIs.
- Control flow / casts: `IF` `IFNULL` `ISNULL` `NULLIF` `COALESCE` `GREATEST` `LEAST` `CAST` `CONVERT`

> A supported function name does not imply that every argument form matches
> MySQL. See the function pages for limitations, including JSON schema validation
> and masking functions.

---

## 7. Stored Routines, Triggers, and Events

### Stored Procedures / Functions

**✅** `CREATE [DEFINER=] {PROCEDURE|FUNCTION} [IF NOT EXISTS]` (IN/OUT/INOUT, RETURNS, DETERMINISTIC, SQL DATA ACCESS, SQL SECURITY, COMMENT), `ALTER`/`DROP`, `CALL`, `SHOW CREATE`, `SHOW {PROCEDURE|FUNCTION} STATUS`, `I_S.ROUTINES` (31 columns)/`PARAMETERS` (16 columns).

As a wodenbase extension, `CREATE OR REPLACE [DEFINER=] {PROCEDURE|FUNCTION}` replaces the complete definition without a separate DROP. It supports changing parameters, function return types, and bodies, preserves routine grants, and requires CREATE ROUTINE plus ALTER ROUTINE when replacing an existing routine. Invalid definitions leave the old routine available. OR REPLACE and IF NOT EXISTS are mutually exclusive; ALTER continues to update characteristics only. See [CREATE PROCEDURE](statement/programmatic/create-procedure.md) and [CREATE FUNCTION](statement/programmatic/create-function.md).

Procedure bodies support the full procedural language: `BEGIN…END`, `DECLARE` variables/CONDITION/CURSOR/HANDLER, `SET`, `SELECT…INTO`, `IF`/`CASE`, `LOOP`/`WHILE`/`REPEAT`, `LEAVE`/`ITERATE`, `RETURN`, `OPEN`/`FETCH`/`CLOSE`, `SIGNAL`/`RESIGNAL`, nested `CALL`, in-procedure `PREPARE`/`EXECUTE` dynamic SQL, and `GET [CURRENT|STACKED] DIAGNOSTICS`.

- **Stored functions execute row by row in SQL expressions**, matching MySQL stored-function evaluation: every user-defined function call executes per row; `DETERMINISTIC` / `NO SQL` remain declared metadata only and do not trigger inlining or constant folding.
- Static SQL in routine bodies is validated at CREATE and compile-cached by schema_version + creation-time sql_mode; function expressions pin a `RoutineProgram` at parse time, so row-by-row execution no longer re-parses or contends for the global compile-cache lock.
- Integer procedure parameters and locals can supply static LIMIT/OFFSET values. Cursors read current values from the declaration scope at OPEN. An in-routine SELECT INTO handler for 1172 sees the first row’s assignments.
- In-procedure SQL-level `PREPARE` uses a connection-scoped lifetime and pre-parsed ASTs that can execute/deallocate across `CALL`s; dynamic SQL captures no locals, and functions/triggers continue to be rejected with 1336.
- SQL PREPARE and COM_STMT prepared `CALL` support IN/OUT/INOUT placeholders; the binary protocol sets `SERVER_PS_OUT_PARAMS` on the OUT-parameter single-row result set.
- `GET CURRENT/STACKED DIAGNOSTICS` uses a multi-condition, 1-based condition area; an `SQLWARNING` HANDLER can capture class-01 warnings produced by a statement, and named CONDITIONs can be used with SIGNAL/RESIGNAL.
- Diagnostic object fields (`CONSTRAINT_NAME`, `TABLE_NAME`, and related items) preserve explicit SIGNAL/RESIGNAL information. Engine conditions without that structured information return an empty string; object names are not inferred from error messages.
- Direct functions and static nested `CALL`s pin their version within the statement's MDL batch; both direct and nested calls check routine-level `EXECUTE`.
- Block-level locals, conditions, and cursors are lexically scoped; declaration order, duplicate declarations, and `LEAVE` / `ITERATE` labels are validated at creation/recompilation.
- Parameters, locals, OUT/INOUT, and RETURN reuse the DML type-conversion implementation; argument evaluation and IN/INOUT assignment use the caller's mode, while the procedure body/locals/RETURN use the creation-time `sql_mode`; on routine exit the caller's database, security identity, roles, and mode are restored.
- Cursors consume a `ResultCursor` with bounded streaming FETCH; they are released automatically when leaving the declaring block or unwinding an exception. Cursor references and FETCH variables are validated at CREATE; FETCH arity is checked before consuming a row, including for empty cursors.
- Lock waits retry the failed atomic SQL child within a CALL, preserving completed child effects. Routine result sets localize TIMESTAMP values using the session time zone. Read-only stored functions work on physical replicas; attempts to write return a read-only error without failing the instance.
- SQL PREPARE inside procedures uses the same semantic validation and result metadata as session-level PREPARE. SHOW PROCEDURE/FUNCTION STATUS enumerates all visible schemas regardless of the current database.
- HANDLER **specificity precedence** (errno > SQLSTATE > generic class); duplicate conditions in the same block and undeclared named conditions are rejected at CREATE. `SIGNAL`/`RESIGNAL` information items may use locals, parameters, user variables, and expressions.
- SQL SECURITY DEFINER validates routine EXECUTE for both the caller and the DEFINER; the rejection code is 1370, and in-body table privilege denials remain 1142.
- **sql_mode capture + replay** at CREATE/ALTER time (including the empty mode).
- The parser consumes optional sqlparser AST fields explicitly: index/SHOW
  unsupported modifiers return an explicit error; interior expression fragments must be fully consumed.
- Parser scratch memory and the bulk VALUES worker stack enter the unified governor's
  `ParserTransient` category; parallel workers use a process-level cap and fall back to serial parsing when the budget is insufficient.
- The handshake, `@@version`, binlog, and `/*!MMmmrr ... */` share the 8.0.46 version source of truth; parse errors
  preserve sqlparser's real line/column and the corresponding UTF-8 byte offset.
- `max_sp_recursion_depth` (default 0; procedures exceeding it report 1456; function recursion always reports 1424). Procedural block parsing has a separate 64-level nesting guard with an explicit parse error.
- Inside functions: no result sets (1415), no commits (1422), no dynamic SQL (1336), no writes to the calling statement's tables (1442).
- Non-SQL `LANGUAGE` is explicitly rejected; ❌ deliberately not done: `UNDO` handlers (MySQL lacks them too) and the physical `mysql.proc` table (removed in 8.0).

### Triggers

**✅** `{BEFORE|AFTER} {INSERT|UPDATE|DELETE} ... FOR EACH ROW [{FOLLOWS|PRECEDES}]`, `DROP TRIGGER`, `SHOW CREATE TRIGGER`, `SHOW TRIGGERS`, `I_S.TRIGGERS` (22 columns).

- Full row-level coverage: multi-row INSERT / INSERT…SELECT / ODKU / REPLACE / IGNORE / LOAD DATA, single-table + multi-table UPDATE/DELETE, and partitioned tables.
- NEW is writable only in BEFORE, OLD is never writable (1362); writes to the triggering table are rejected (1442); illegal `OLD` in INSERT / `NEW` in DELETE → 1363; generated columns are readable. BEFORE assignments to generated fields are ignored and storage recomputes their values. AFTER triggers share the final row image.
- Non-base-table targets: views → 1347, temporary tables → 1361; DEFINER privilege violation → 1227.
- Trigger chains have a resource-protection depth limit of 32 by default, including enclosing routine frames. `WB_TRIGGER_MAX_DEPTH` overrides this server limit; exceeding it reports 1456 and rolls back the statement. Direct and indirect writes to an active triggering table report 1442 independently of this limit.
- ❌ Deliberately not done: `FOR EACH STATEMENT` (absent from MySQL 8.0), FK cascades firing no triggers (same as MySQL), `TRUNCATE` firing no triggers.

### Event Scheduler

**✅/➕** `CREATE [DEFINER=...] EVENT [IF NOT EXISTS]`, `ALTER`/`DROP EVENT`, `SHOW EVENTS`/`SHOW CREATE EVENT`, `information_schema.events`, and the `event_scheduler` sysvar. `CREATE OR REPLACE EVENT` is a wodenbase extension.

- Workers revalidate queued definitions before starting. An expired AT or ENDS with PRESERVE disables the event (1544). Without PRESERVE, CREATE skips it (1588) and ALTER rejects the new schedule (1589). ALTER EVENT DO captures the replacement body’s SQL mode and connection character settings.
- Persisted `mysql.events` (sql_mode / time_zone snapshots); a per-engine background scheduler thread uses `Notify` wakeups and a bounded worker pool, independent events may run concurrently, and bodies check privileges under the definer identity.
- Recurring executions of the same event may overlap, as in MySQL 8.0. Each execution starts with a fresh statement clock and replays the stored mode, including an empty `sql_mode`.
- `ALTER EVENT` without an explicit DEFINER adopts the altering account as definer to prevent retaining another account's authority. `ORIGINATOR` currently reports the local `server_id`; the original creator's server ID is not persisted across native replication.
- `ON SCHEDULE AT/EVERY … STARTS/ENDS`, `ON COMPLETION [NOT] PRESERVE`, calendar interval stepping (month-end clamp) + MICROSECOND + 11 compound units, and skipping missed periods.
- CREATE/ALTER compound bodies support `BEGIN … END`, locals, branches, loops, and exception handling; one-shot PRESERVE events keep their definition after completion and become DISABLED.
- Runtime modification after starting with `WB_EVENT_SCHEDULER=disabled` reports 1290; ON/OFF can be toggled dynamically.
- AT/STARTS/ENDS do not accept numeric times (including MySQL's compact numeric date spellings); Unix seconds require explicit `FROM_UNIXTIME()`. EVERY rejects non-positive intervals, and each component is capped at 2147483647.
- `LAST_EXECUTED` is shown in the event's time zone, and `DATABASE_COLLATION` stores the owning database's default collation. Syntax is in [CREATE EVENT](statement/programmatic/create-event.md).

---

## 8. Metadata and Observability

### information_schema / performance_schema / sys / mysql

| Schema | Status |
|---|---|
| `information_schema` | ◑ MySQL's fixed catalog lists 79 tables/733 columns; 76 tables/717 columns are supported, the other 3 catalog views (RESOURCE_GROUPS, TABLESPACES, TABLESPACES_EXTENSIONS) are explicitly rejected; some registered tables return empty with documented reasons |
| `performance_schema` | ◑ Tables with producers return real data; registered tables without producers return empty with documented reasons |
| `sys` schema | ◑ Compatibility views built on IS/PS; results are limited by underlying producer coverage |
| `mysql` system schema | ◑ Privilege/help/tz/cost surfaces; tables without producers return empty with documented reasons |

- **PS tables with real data sources**: `threads`, `setup_*`, `events_statements_*`, `events_waits_*`, `events_errors_summary_*`, `data_locks*`, `global_status`, `session_status`, `persisted_variables`.
- The 111 MySQL 8.0.46 Community `performance_schema` table definitions follow
  the MySQL schema; structural alignment does not imply identical metric semantics.
  Another 14 optional plugin/enterprise tables are retained separately. See
  [Performance Schema](performance-schema.md) for collection and memory limits.
- **Row-level privilege filtering**: schemas, tables, columns, views, routines,
  triggers, and events are filtered by the querying user's global, database,
  table, column, and active-role privileges. Diagnostic views enforce `PROCESS`
  where required. Runtime configuration cannot disable privilege filtering.
- **Data dictionary source of truth**: the catalog's source of truth is the data dictionary heap (`mysql.tables/columns/indexes/foreign_keys/…`); the raw DD heap is invisible to clients, exposing only the public SHOW / IS / mysql projections.

`information_schema` uses a single registry that currently registers **107 surfaces**:
76 MySQL 8.0.46 Community standard tables, 3 historical compatibility tables,
7 optional plugin-compatibility tables, and 21 wodenbase-native views. Zone-map
diagnostics are exposed as `WB_ZONE_MAPS` and `WB_ZONE_MAP_STORAGE`.
RESOURCE_GROUPS, TABLESPACES, and TABLESPACES_EXTENSIONS are not registered and do not participate in SHOW/IS
catalog echoing; direct access explicitly returns 1235.
Every table must explicitly declare a real producer or a documented-empty
declaration with a reason (`honest_empty` in the machine matrix); a registered
table without an implemented producer no longer implicitly
returns an empty set. `SHOW PLUGINS` and `INFORMATION_SCHEMA.PLUGINS` share one
plugin list, and `KEYWORDS` uses the full fixed 751-row dataset from MySQL 8.0.46.

Of the 76 supported Community tables, 66 have data producers. This includes
buffer frames, CLOCK replacement, resident index pages, session temporary
tables and opt-in session profiling. The dynamic GLOBAL variable
`innodb_ft_aux_table` selects the full-text configuration and persistent
postings. The ten compatibility-only tables cover six page-compression
views, three full-text queues or caches and session temporary tablespaces.
The machine matrix also records each object's data source of truth,
privilege policy, replication semantics, pushdown-eligible fields, and compatibility classification.

Standard table definitions follow MySQL 8.0.46, including character, numeric,
and temporal column metadata.

**System schemas**:

- `information_schema`: the full set of mainstream MySQL 8.0 views — `schemata`/`tables`/`columns`/`statistics`/`table_constraints`/`key_column_usage`/`views`/`routines`/`triggers`/`partitions`/`referential_constraints`/`parameters`/`events`/`check_constraints`/`character_sets`/`collations`/`engines`/`processlist`/`keywords`/`plugins`/`st_spatial_reference_systems`/`st_geometry_columns` plus the various `*_privileges`, `role_*_grants`, and `*_extensions`, along with the complete `innodb_*` family (`innodb_trx`, `innodb_lock_waits`, `innodb_buffer_page`, `innodb_tables`, `innodb_indexes`, `innodb_ft_*`, `innodb_metrics`, …).
- `performance_schema`: `events_statements_*`, `events_waits_*`, `events_transactions_*`, `events_stages_*`, `data_locks`/`data_lock_waits`, `metadata_locks`, `threads`, `setup_*`, `global_status`/`session_status`, `*_variables`, `host_cache`, `file_summary_by_instance`, `status_by_{account,host,thread,user}`, etc.
- `sys`: the `sys_config` base table + all summary/analysis views (`host_summary*`, `user_summary*`, `schema_*`, `statement_analysis`, `memory_*`, `io_*`, `waits_*`, …), each with an `x$` raw variant.

Virtual system tables have no user-storage row identities. Locking reads of
`information_schema` are rejected (1142 for FOR UPDATE, 3550 for FOR SHARE);
`performance_schema` permits FOR SHARE over its immutable instrumentation
snapshot and rejects FOR UPDATE. Row locking of virtual `mysql` catalog tables
returns 1235; use account DDL/DCL rather than direct catalog writes. LOCK TABLES
rejects `information_schema` and `performance_schema`. FILES and InnoDB file
metadata use paths relative to the data directory. TABLE_CONSTRAINTS_EXTENSIONS
lists actual public indexes; heap tables do not invent an implicit PRIMARY index.

`sys.sys_config` settings are written to `system/sys_config.json` under the
data directory, with a single statement committing via atomic file replacement;
DML inside explicit transactions/XA returns a not-supported error to avoid a
spurious success result on rollback. Successful standalone changes are recorded
in WAL and included in native replication and physical/PITR recovery. The InnoDB
name in `SHOW CREATE TABLE` exists purely for MySQL-compatible display.
- `mysql`: `user`, `db`, `tables_priv`, `columns_priv`, `procs_priv`, `global_grants`, `role_edges`, `default_roles`, `password_history`, `help_*`, `time_zone*`, `server_cost`/`engine_cost`, `innodb_{table,index}_stats`, `slave_*_info`, `gtid_executed`, etc.; `general_log`/`slow_log` are CSV-engine tables.

➕ **wodenbase-specific IS views** (namespaced by the `WB_` prefix): `WB_DDL_JOBS`, `WB_INDEXES`, `WB_PREPARED_XA_TRANSACTIONS`, `WB_CURSORS`, `WB_CACHES`, `WB_PLAN_CACHE_ENTRIES`, `WB_VECTOR_INDEXES`, `WB_MEMORY_ADVISOR`, `WB_UNDO_HISTORY`, `WB_TEMPORAL_HISTORY`, `WB_STATS_HEALTH`, `WB_ZONE_MAPS`, `WB_ZONE_MAP_STORAGE`, `WB_SEQUENCES`, `WB_ROW_SECURITY_POLICIES`, `WB_AI_MODELS`, `WB_AI_CONNECTIONS`, `WB_AI_SECRETS`, `WB_AI_RUNTIME_STATUS`, `WB_RECYCLEBIN`, `WB_ENGINE_STATUS`.

Native table and column names follow the [metadata naming contract](metadata-naming.md).

See [system metadata coverage](system-metadata-coverage.md) for the four
schemas, compatibility-only objects and the supported modes of system procedures.

The machine-readable [metadata compatibility matrix](mysql80-metadata-compat-matrix.json)
contains 107 registered surfaces: 76 Community, 3 legacy, 7 optional-plugin and
21 wodenbase-native entries. `WB_SEQUENCES` exposes catalog-backed recovery and
synchronization state, filtered by SELECT/UPDATE privileges on each sequence.

### SHOW Statements

**✅ High-priority MySQL 8.0 SHOW coverage landed.** Coverage: `SHOW PLUGINS`, `SHOW OPEN TABLES`, `SHOW PRIVILEGES` (~60+ rows), `SHOW ENGINE <name> {STATUS|MUTEX}`, `SHOW [EXTENDED] COLUMNS/TABLES`, `SHOW STATUS` (GLOBAL/SESSION distinguished), `SHOW PROCEDURE/FUNCTION STATUS`, `SHOW BINARY LOGS` (with the `Encrypted` column), `SHOW MASTER LOGS`, `SHOW PROCESSLIST` (row-level scoping by the PROCESS privilege), account-privilege-filtered `SHOW {DATABASES,TABLES,TABLE STATUS}`, `SHOW SLAVE/REPLICA STATUS` (legacy column-name mapping + deprecation 1287).

- `SHOW {PROCEDURE|FUNCTION} CODE` reports a clean 1235.
- `SHOW STATUS`'s real collection covers connections/threads, `Bytes_*`, `Com_*` for supported commands,
  Handler/DML, buffer/WAL/lock waits, prepared/slow queries, sort spills, replication, and
  the `Wb_*` extensions; GLOBAL/SESSION, `FLUSH STATUS`, PFS `status_by_*`, and
  `sys.metrics` share one unified registry. Per-item design and the documented gaps are in
  [`show-status.md`](show-status.md).
- Enable session `profiling` for statement-level `SHOW PROFILES`, basic `SHOW PROFILE` and `information_schema.PROFILING`. Extended profile types and SHOW requests with profiling disabled return 1235. See [system diagnostics](performance-schema.md). `SHOW TABLE STATUS` Checksum remains unavailable.

### Observability

- **`SHOW ENGINE WB STATUS` / `SHOW ENGINE INNODB STATUS`** return one `Type`/`Name`/`Status` row containing the native wodenbase monitor report. Sections summarize durability, transactions and bounded lock-wait details, WAL/checkpoints, buffer pool/I/O, memory/execution, undo/purge and caches. Full individual metrics remain queryable in `information_schema.WB_ENGINE_STATUS`; both interfaces require global PROCESS (the table returns no rows without it). The InnoDB-named report additionally exposes three legacy exporter aliases: native workload-admission active/queued tasks and pinned MVCC snapshots. These aliases do not assert the presence of InnoDB internals.
- ➕ **`SHOW WB MEMORY` / `SHOW WB MEMORY SESSIONS`**: the former shows current/peak/limit by functional category — data/index/LOB/vector raw pages, storage scratch, undo, SQL cache/executor, hit ratios, and the statistics scope; governed accounting and cache details are distinguished by an attribution field, with only rows marked YES contributing to totals — while the latter shows every connection's active query budget, spills, and retained prepared/CTE caches. Complex ASTs/plans use stable estimates marked `ESTIMATE`, governed categories are marked `CHARGED`, and workspace reservations are marked `RESERVATION`; `NULL` is returned when the OS cannot be sampled or hit ratios have no samples. The session view contains no SQL text.
- **Log destinations**: `log_output={FILE|TABLE|FILE,TABLE|NONE}` controls the
  general and slow query logs. The error log uses its own file destination. Automatic failed-statement diagnostics are off by default (`WB_FAILED_SQL_LOG=1` enables them). When enabled they are limited process-wide to eight failures per one-second window, with a suppression count on the next window that receives a failure. SQL and error text are capped at 4096 UTF-8 bytes before formatting. This limit also covers automatic DDL/slow diagnostics for failed statements; client errors, statement/error counters, and explicitly enabled audit/general/slow logs retain their own behavior.
- **`KILL CONNECTION|QUERY`**, **controlled shutdown/restart** (`SHUTDOWN` / `COM_SHUTDOWN` / `RESTART`, all requiring the `SHUTDOWN` privilege; SIGINT/SIGTERM follow the same graceful sequence).

---

## 9. Vector Search

➕ **wodenbase extension** (MySQL 8.0.46 Community Server has no native vector type or vector index).

- **`VECTOR(n, datatype)`** type: FLOAT32 (default), FLOAT16, BFLOAT16, INT8 and BINARY with native payload storage.
- **Distance functions**: L2 / COSINE / DOT / HAMMING / JACCARD + the pgvector infix operators `<->` / `<#>` (`<=>` conflicts with NULL-safe-eq and is deliberately omitted).
- **HNSW**: `CREATE INDEX … USING HNSW`, with `WITH (metric=..., m=..., ef_construction=..., ef_search=..., quantization=...)`; compressed candidates are re-ranked using visible native heap values.
- **IVF**: `CREATE INDEX … USING IVF`, with `WITH (metric=..., nlist=..., nprobe=..., kmeans_iters=..., train_sample=..., quantization=...)`; queries probe by centroid and inverted list, and `OPTIMIZE TABLE` can retrain.
- **Quantization**: `none` (default), SQ8, SQ4, PQ, and scaled centered BQ for numeric L2/COSINE/DOT. BINARY indexes reject quantization. COMMENT is descriptive text and former parameter syntax is rejected.
- **Training and diagnostics**: PQ requires at least `2^pq_bits` training rows; pending models execute exact scans. `EXPLAIN` reports quantization and the effective re-ranking pool; `information_schema.WB_VECTOR_INDEXES` reports configuration, training state, model/code bytes, exceptions, and query counters. See [vector datatypes and indexes](vector-indexes.md).
- **Queries**: `ORDER BY DISTANCE(...) LIMIT k` goes through the unified `VectorIndexScan`; no index, small tables, or `NO_VECTOR_INDEX` take the exact `VectorBruteScan` (partitioned tables included).
- **Parameterized KNN**: prepared / auto-param; the plan cache keys the query-vector expression instead of hard-coding the first vector.
- **Transactions and boundaries**: transaction deltas provide read-your-writes; shared vector index changes follow commit, rollback, savepoint, and XA boundaries. Invalid vector values report 50001 and dimension mismatches report 50002; cosine indexes reject zero vectors. LIMIT/OFFSET and visibility rules apply to both exact and approximate paths, but ANN candidate selection does not guarantee the same nearest-neighbor rows or recall as a brute-force scan.
- **Two storage backends** (`WB_VECTOR_STORAGE`, default `paged`): HNSW and native IVF use the shared `.hvec` page container, both incorporated into the buffer pool and physical WAL; the `memory` backend uses in-memory graph/inverted structures respectively and serves as the diffing oracle.
- **Operations/import**: `LOAD DATA`/`LOAD XML` accept `[x,…]` text; `WB_LOAD_DATA_VECTOR_FORMAT=base64` accepts little-endian f32; `OPTIMIZE TABLE` performs HNSW compaction or IVF retraining.
- **Replication**: wodenbase row-based binlog encodes VECTOR as a MySQL `LONG BLOB` with a `WBVEC3` typed envelope. MySQL can store those bytes in a BLOB, and a wodenbase replica validates the vector datatype, dimension, and payload.
- GUCs: `wb_hnsw_*`, `wb_ivf_*`; hints are `HNSW_EF(n)`, `IVF_NPROBE(n)`, and `NO_VECTOR_INDEX`.

---

## 10. Replication

wodenbase supports two replication paths. Use MySQL binlogs for logical changes across compatible servers and native WAL for a physical wodenbase standby. The `WB` keyword identifies native replication commands.

### MySQL → wodenbase (as a Replica Receiver)

**◑ Row-based replica receiver.** The receiver is a core capability included in every build.

- **IO / SQL threads physically separated**: the IO thread pulls the source binlog into the relay log, and the SQL thread tails the relay and applies per transaction; `START|STOP REPLICA [IO_THREAD|SQL_THREAD]` start/stop them independently.
- `CHANGE REPLICATION SOURCE TO` / `RESET REPLICA`; file/position, GTID auto-positioning, filtering, `SOURCE_DELAY`, `SOURCE_CONNECT_RETRY`, TLS/mTLS, and `START REPLICA UNTIL` genuinely work. `SOURCE_RETRY_COUNT` bounds reconnects. New channels default to 60 seconds between reconnects. The negotiated heartbeat respects relay sync and receive deadlines. TLS version/ciphersuite options are advisory and emit warnings.
- Receiver semi-sync is opt-in via `rpl_semi_sync_replica_enabled` (legacy alias `rpl_semi_sync_slave_enabled`). It takes effect on new IO connections, and the receiver acknowledges only durable relay transaction boundaries.
- A wodenbase instance accepts one active channel per upstream source.
- `SHOW REPLICA STATUS` aligned to 60 columns + separated IO/SQL thread states + real error backfill + `SHOW RELAYLOG EVENTS`.
- The connection requires the source to use `binlog_format=ROW` / `binlog_row_image=FULL`, otherwise 1235.
  **The receiver supports `PARTIAL_JSON`**: JSON_DIFF is applied to the full before-image before writing;
  a missing full image or mismatched target type fails explicitly. This does not mean MINIMAL/NOBLOB is received.
- Both serial and parallel appliers support [transaction retries](statement/replication/start-replica.md#transaction-retries) for row-apply deadlocks and lock wait timeouts. The global `replica_transaction_retries` defaults to 10.
- ◑ The default single applier can share durability barriers. With `WB_REPL_APPLY_WORKERS` above 1, independent GTID row transactions can execute concurrently with source-ordered commits and rollback of failed successors. The coordinator uses primary and unique key dependencies. `replica_parallel_workers` is read-only and `replica_parallel_type` has no scheduling effect. See [resource configuration](configuration-resources.md).
- The receiver supports compressed transaction payloads and negotiates zlib, zstd or uncompressed connections separately. Semi-sync reception requires `uncompressed` to be allowed.
- Restoring an exact wodenbase full base with a valid GTID baseline can seed the executed history for `SOURCE_AUTO_POSITION=1`. Later PITR targets have no automatic baseline.

STRICT apply errors remain errors after STOP/START or restart. Recovery skips a row transaction only when an apply receipt committed atomically with its data proves that the same source UUID and boundary were already applied; relay replay does not force IDEMPOTENT mode.

Connection failures use the configured retry interval and retry limit. See [source options](statement/replication/change-replication-source.md#source-options). Deterministic source binlog errors stop the IO thread.

A forwarding replica preserves the upstream GTID across row transactions and supported DDL, including atomic CTAS. The applier samples `log_replica_updates` once per transaction. A pending local binlog publication ends the apply batch. An automatic-position request that requires unavailable history fails with error 1236 and lists missing intervals. A receiver with filtered changes still needs a snapshot consistent with its intended downstream data. GTID equality alone cannot validate a filter or a preexisting data set.

### wodenbase → MySQL (as a Binlog Source)

Native physical replicas do not synthesize MySQL row binlog events from physical WAL.
MySQL binlog dump requests on such replicas return 1235; connect the downstream
MySQL-protocol consumer to the native master. `log_replica_updates` applies to
the independent MySQL row-event receiver, not native physical apply.

**◑** `sync_binlog` / `max_binlog_size` / `log_replica_updates` are writable at runtime.
`sync_binlog=N` counts commit groups and `max_binlog_size` controls transaction-boundary
rotation. `max_binlog_cache_size`, `max_binlog_stmt_cache_size`, and `expire_logs_days`
are read-only compatibility variables. `binlog_format` / `binlog_row_image` /
`binlog_row_metadata` and friends are
boundary-validated (supported values are idempotent, others report 1231).

`binlog_row_metadata=FULL` emits column names and visibility, plus numeric
signedness, column collation IDs, ENUM/SET collations and member lists,
geometry subtypes, and primary-key column positions and prefix lengths where
applicable. FDE events retain their checksum trailer under
`binlog_checksum=NONE`. Subsequent events then omit checksums.

GTID dump excludes already executed transactions throughout the stream, including
sets with holes and exclusions spanning bounded batches or rotated files.
Character column row bytes and TABLE_MAP charset metadata follow the declared
column charset; QUERY_EVENT SQL follows its advertised client charset, on both
source encoding and replica decoding. Binary columns retain their original bytes.
Ordinary DDL uses standalone GTID/QUERY events; atomic CTAS, including an empty
result, uses BEGIN/CREATE … START TRANSACTION/rows/XID and the appropriate GTID
statement flag. Statement-based data changes in QUERY_EVENT are rejected even
when a source session overrides the previously checked global ROW setting.
Consistent snapshots pin file position and GTID set together. `SET GLOBAL gtid_purged`
supports MySQL 8.0 replacement and `+` append semantics, including the version-comment
syntax emitted by mysqldump. Imported history is WAL-durable with binary logging
on or off, is included in `gtid_executed` and replica auto-position, and prevents
reapplying imported transactions. Invalid sets and overlapping additions fail
without publishing the import. Stop replica SQL threads before changing GTID
history if transactions are applying; prepared XA transactions must be resolved first.
Default `mysqldump` table locking supports views and their underlying tables as
well as exposed virtual `mysql` tables. Privilege-table read locks block authorization
catalog mutations until unlock. Full-database export does not imply support for
restoring raw system privilege-table DDL/DML: use account/role DDL and GRANT/REVOKE
for those catalogs; unsupported direct catalog writes remain explicit errors.

#### View dependencies in mydumper dumps

For new exports, pass `--table-engine-for-view-dependency=InnoDB` to
**mydumper**. The engine is written into the dump before myloader runs.
wodenbase rejects `ENGINE=MEMORY` with error 1286 because its persistent
tables cannot provide MEMORY's volatile-row semantics.

For a completed flat SQL dump with uncompressed view files from mydumper
1.0.19, prepare a separate copy before loading it into an empty target:

```bash
python3 scripts/prepare_mydumper_views.py /path/to/dump /path/to/new-copy
myloader --directory=/path/to/new-copy --checksum=fail
```

Supply the target connection settings separately. Use a trusted, immutable
source and allow space for a full copy. The script requires backtick metadata,
matching view DDL files and the generated integer-only placeholder format.
It changes only the engine in those placeholders. It preserves the source,
data, real table engines, view SQL and all recorded checksums. If the layout
is unsupported, take a new export with the option above. A failed import can
leave objects behind. Retry in a fresh empty database.

Common view definitions qualify bound source columns with their schema/table
or alias, matching MySQL presentation. Complex view shapes that use the original
SQL fallback can still have different definition text/checksums even when
the restored view executes correctly. In particular, the stored query uses
the same cross-product representation for a comma list and a conditionless
`CROSS JOIN`. The printer uses the flat comma-list presentation. For strict
view checksums, use an explicit `JOIN` with the same operands and predicates.
When a projection alias shadows a column in a window's ORDER BY, qualify the
source column with its table name. Simple nonrecursive chains of CTEs may
also be expressed as nested derived tables. Check equivalence before changing
a view, especially when it has multiple references or volatile expressions.
Keep strict checksum verification enabled.

SHOW CREATE VIEW and information_schema
re-render common definitions from the stored semantic query, including views
created by earlier binaries, without rewriting the catalog or reparsing SQL.
Invalid views with missing dependencies retain their saved canonical fallback
when rebinding cannot resolve the source. Verify restored definitions and row data alongside the tool's checksum diagnostics.

- **Multiple statements per packet**: a single `COM_QUERY` under `CLIENT_MULTI_STATEMENTS` can mix session state, DDL, and DML; autocommit DML each forms its own GTID/XID, explicit transactions are aggregated and published once, and DDL writes an independent QUERY_EVENT at implicit-commit boundaries; the first error stops processing and subsequent statements are not logged.
- **Semisynchronous transport**: semi-sync binlog dumps require an uncompressed connection. A compressed semi-sync dump returns error 1235 before sending events; it never silently degrades ACK handling. Ordinary compressed SQL and asynchronous binlog dumps remain supported.
- **Packet limits**: existing connections retain their `max_allowed_packet` snapshot, including accumulated prepared long data. `SET GLOBAL max_allowed_packet` seeds new connections; RESET CONNECTION and CHANGE USER refresh session defaults.
- **Semisynchronous source side**: `rpl_semi_sync_source_*` (+ the legacy `master_*` aliases) are real sysvars, `Rpl_semi_sync_source_*` SHOW STATUS is real, and the synchronous-ack release-commit loop works end to end. **OFF by default**.
- ❌ The source requires `binlog_format=ROW` and `binlog_row_image=FULL`.
  It rejects STATEMENT/MIXED and MINIMAL/NOBLOB with 1231.
- ◑ The source accepts `binlog_row_value_options=PARTIAL_JSON` without a
  warning and still emits full JSON after-images.
  `binlog_transaction_compression=ON` returns 1231.
  [MySQL binary-logging options](https://dev.mysql.com/doc/refman/8.0/en/replication-options-binary-log.html)

### wodenbase → wodenbase Native Physical Replication

➕ **wodenbase extension** (`WB_REPL_PORT` 3316): protocol v5, format fingerprints,
mTLS, received/durable/applied watermarks, slots/retention, staged base backups, timeline/fencing,
and manual controlled switchover. SQL surface: `CHANGE WB MASTER TO` / `START|STOP|RESET WB REPLICATION` /
`STOP|RESUME MASTER WRITES` / controlled or `FORCE FENCED` `PROMOTE TO MASTER` /
`DEMOTE TO REPLICA` / `SHOW WB {MASTER|REPLICA} STATUS|REPLICAS`. No automatic leader election;
downstream MySQL binlog positions are not guaranteed to be continuous after promotion. See [`native-replication.md`](native-replication.md) for details.

---

## 11. Storage Engine and Persistence

wodenbase has a single physical storage engine (named `wodenbase`) that implements MVCC,
WAL, undo, and crash recovery. `SHOW ENGINES` and `information_schema.ENGINES`
also show the `InnoDB` compatibility alias;
`ENGINE=InnoDB` is still executed by the wodenbase engine. It neither reads nor
writes InnoDB tablespaces, redo/undo, or data dictionary formats.
`ENGINE=MyISAM` declarations are converted to this same native transactional
storage with warning 1235 and normalized to `InnoDB` in metadata and binlog
DDL. Native rollback, locking, and foreign-key enforcement apply; MyISAM
nontransactional behavior, table locks, and `.MYD`/`.MYI` files are not preserved.

- **MVCC**: the source of truth for visibility is the heap row header; index-only scans check the heap MVCC
  header when necessary and can short-circuit when the B-tree leaf `page_max_trx_id` satisfies the safety condition. The project has removed
  visibility-map files.
- **WAL**: segmented, with group commit and parallel redo. `WB_WAL_SYNC_METHOD`
  defaults to `fsync` on macOS and `fdatasync` on Linux. On macOS, select
  `fullfsync` to request a flush through the device write cache.
  [Durability configuration](configuration-resources.md)
- **undo**: segmented + two-tier images (in-memory cache + on-disk segments), with `WB_UNDO_*` controlling retention/compression; a per-transaction undo cap guards against runaway large transactions.
- **LOB / overflow**: the inline ↔ overflow threshold is `wb_lob_inline_max`; up to 4 GiB is supported; optional transparent lz4 compression (`wb_lob_compression`).
- **Zone Map**: ➕ enabled by default for persistent user tables; persisted per storage object as **v8 `.zm` paged files**,
  with standard page v3 (16 KiB), managed through the shared buffer pool, page checksum/LSN, and physical redo.
  There is no separate summary cache or v5 manifest publication chain. Typed bounds, NULLs, and Exact/Bloom
  membership drive serial/parallel/vectorized pruning, always retaining the heap residual; it falls back conservatively when data is missing, summaries are untrusted,
  snapshot boundaries are unmet, or the optional memory budget is insufficient. Incompatible formats still refuse to start, and physical corruption is handled under the
  storage verification/recovery rules — no promise that all corruption can be ignored.
  `wb_buffer_pool_quota_zone_map_pct` defaults to `0` (general eviction policy); the old private cache variables
  have been removed. See [Storage Format](storage-format.md) for current
  layouts and constraints.
- **Buffer pool and governor**: `WB_MEMORY_TARGET` derives the raw page and executor
  budgets. Unified reservations cover buffer frames, storage scratch, undo, selected SQL cache
  estimates, executor batches, materialized responses and protocol buffers. Optional caches can
  skip insertion or evict entries. Required allocation failures can return 1037/HY001.
- **Durability modes**: `WB_DURABILITY` (`strict` by default / `relaxed` for stress testing / `memory` for tests).

### Disk Layout

```
system/wal/                    WAL segments
system/undo/                   undo manifest + segments
system/replication/            role / progress / relay log / slots
system/tmp/                    temporary table/index/spill files
system/commit-ledger.v1        source of truth for AS OF commit-timeline correctness
system/history-index.v1        degradable sidecar that accelerates historical old keys
ddl/                           DDL intent log (crash safe)
objects/tables/<storage_id>/<generation>.{heap,lob,zm}
objects/indexes/<storage_id>/<generation>/<index_id>.{idx,hnsw,hvec}
mysql.sequences / mysql.sequence_values   sequence definitions and recovery state in catalog heaps
```

### Persistent Format Versions

Current format versions are listed in
[Storage Format Versions](storage-format-versions.md).
The current WAL uses generic PageDelta records. Physical backups, checkpoints,
and native replication cover Zone Map pages.

> Physical formats are version-checked at startup. Incompatible physical
> formats require logical migration into a fresh `WB_DATA_DIR`; see
> [Changing Versions](changing-versions.md). File roles and recovery boundaries
> are described in [Data Directory, Persistence, and Recovery](storage-format.md).

### Time Travel Queries

**◑** Standard table-level `FOR SYSTEM_TIME AS OF <expr>` is supported. The expression may use time literals,
prepared parameters, `NOW()`/`CURRENT_TIMESTAMP`, and deterministic temporal arithmetic, and is evaluated exactly once
at statement start. Base tables inside JOINs, subqueries, CTEs, UNIONs, and view definitions may have independent time points; views, CTEs,
derived tables, temporary tables, system tables, locking reads, and DML target tables themselves do not accept AS OF.
The history window is controlled by `wb_undo_retention_ms`, default `0`; structural DDL boundaries return 50041, windows that are too old return
50040, and invalid times return 50042/22007. Historical KNN on HNSW/IVF deterministically falls back to an exact heap scan.

The persistent commit ledger and undo restart recovery are implemented; transaction-level `HistoryIndexBatch`, the persistent
`history-index.v1`, WAL tail repair, and corruption degradation let ordinary B-trees still hit historical old keys after restart.
Historical FULLTEXT queries compute membership and BM25 from MVCC-visible text
rather than current postings. This is a retained-history feature: it cannot
recover already-purged undo or cross structural schema epochs, and historical
special-index queries can require a full scan. See [time travel](time-travel.md)
for examples and operational boundaries.

---

## 12. Privileges and Security

**✅/◑ MySQL 8.0-style privilege model.**

Privilege checks cover DML, view and event definers, trigger pseudo-rows,
columns read by DML, role revocation, and object DDL and maintenance operations.
Cached plans do not bypass the current account's privileges.
This section documents authorization behavior within the compatibility scope
defined above. For account, TLS, credential, and network configuration, follow
the [security deployment guide](security-deployment.md) and validate the
deployment against the application's security requirements.

- [SHOW PRIVILEGES](statement/account/show-privileges.md) lists static privileges and registered dynamic names. Registration alone does not establish support for an associated product feature.
- [SHOW WB AUTH](statement/account/show-wb-auth.md) provides role paths, credential-free assignment export and aggregate status as wodenbase extensions.
- **Roles**: `CREATE ROLE`, `GRANT`/`REVOKE` (requires `ROLE_ADMIN` or `WITH ADMIN OPTION`, otherwise 3523), `SET ROLE ALL EXCEPT`, `SET DEFAULT ROLE`, `mandatory_roles`, `activate_all_roles_on_login`. The role closure is reflected in `SHOW GRANTS`.
- **Account-management atomicity**: multi-account `CREATE/DROP/RENAME` fully validates before committing; statement-wide SSL/resource/password options apply to all accounts, and `IF [NOT] EXISTS` produces a 3162/3163 Note; target conflicts never overwrite accounts.
- **Dynamic and system privileges**: `SYSTEM_USER`, `ROLE_ADMIN`, `CONNECTION_ADMIN`, and friends are unified as registered dynamic privileges; the SQL system account is separated from the internal recovery/apply principal, and modifying the system account requires `SYSTEM_USER`.
- **Authorization extensions**: `GRANT ... AS ... WITH ROLE`, `CREATE USER ... DEFAULT ROLE`, scope validation, mandatory-role delete protection, and restriction propagation are wired up; `mysql.proxies_priv`/`password_history` return real rows. There is currently no proxy authentication plugin; `GRANT PROXY` returns 1235 (not supported); `REVOKE PROXY` can clean up existing grants.
- **Column-level grants**: column privileges are checked across subqueries; references that cannot be resolved to individual columns require table-level privileges.
- **Privilege enforcement**: checks include active roles and SUPER implications. `read_only`, `SET GLOBAL`, and row visibility in `SHOW` use the account's effective privileges rather than treating the name `root` as special.
- **Password policy**: the validate_password component (see [§5](#5-set-and-system-variables)); `SET PASSWORD … REPLACE/RETAIN CURRENT PASSWORD`; `default_password_lifetime` drives login-time password expiry.
- **Credential protection**: password history stores plugin hashes and checks salted hashes via the plugin verifier; `SET PASSWORD TO RANDOM` uses the OS CSPRNG; credential DDL is uniformly masked in general/slow/audit/PFS/console logs.

---

## 13. Key Boundaries and Unsupported Items

### SHOW PROCESSLIST and Thread States

`SHOW [FULL] PROCESSLIST`, `information_schema.PROCESSLIST`,
`performance_schema.processlist/threads`, and `sys.processlist` share one live
snapshot. The `db` column in SHOW is SQL `NULL` when a connection has no
selected database.
Idle connections have SQL `NULL` in `State` and `Info`. Foreground connections
include the client source port in `Host`, and non-`FULL` `Info` is truncated
to 100 Unicode characters. When a protocol prepared statement executes,
`Command=Execute` and `Info` keeps the original PREPARE SQL.

Wired foreground states include `starting`, `checking permissions`, `Opening tables`,
`optimizing`, `preparing`, `executing`, `update`, `updating`,
`Sorting for order`, `Sorting for group`, `Removing duplicates`, `User sleep`,
`User lock`, the main DDL/maintenance states, object-type-differentiated
metadata lock waits, `Waiting on cond`, `Rolling back`, `Sending to client`,
`query end`, and `Killed`.
Row-lock waits reuse the current DML state (for example `updating`), consistent
with MySQL 8.0.

The wodenbase SQL forms of `SHOW [FULL] PROCESSLIST` append nullable live statement
diagnostics after the eight MySQL columns. For foreground SQL older than one
second, they can report elapsed milliseconds, stage progress, and the current
wait. Binary prepared SHOW statements return the same extended metadata and
use the same direct snapshot as text SHOW. Applications using the legacy
`COM_PROCESS_INFO` command or the system views receive their existing column
layouts. See
[SHOW PROCESSLIST](statement/metadata/show-processlist.md).

Only service threads visible in the MySQL process list are shown in the
background: the event scheduler and its execution workers, Binlog Dump, and the
replication IO/SQL threads. Replication states use MySQL 8.0.26+
source/replica terminology; the replication SQL thread's `Time` is the seconds
since the last applied source event. Internal maintenance threads such as
ordinary undo purge, checkpoint, automatic statistics, and Zone Map are not
shown. Background observation rows are governed by the unified `SystemMetadata`
memory budget; on insufficient budget the optional row is skipped without
stopping the background service. This change modifies no persistent format
versions.

Unsupported features normally return `ER_NOT_SUPPORTED_YET` (1235/42000). Syntax errors, invalid variable values, and
object states use more specific MySQL errnos; unwired statements must not
degenerate into no-ops.

**SQL and Objects**

- The `HANDLER` statement.
- Cross-base-table UPDATE (1393) and DELETE (1395) on join views and other unimplemented shapes;
  single-target UPDATE over INNER/CROSS JOIN directly projected views is supported — see §2 for the specific limitations.
- UPDATE/DELETE `RETURNING` that genuinely modifies multiple target tables; single-target JOIN DML is available.
- [Query expansion](fulltext-search.md#query-expansion) on tables with row security enabled returns 1235.
- The non-standard spelling `GROUP BY ... WITH CUBE`; use the wodenbase extension
  `GROUP BY CUBE(...)` instead. `ROLLUP(...)`, CUBE, and row constructors themselves are already supported.
- MERGE, PostgreSQL `ON CONFLICT`, UPDATE FROM, and data-modifying CTEs.
- Non-SQL LANGUAGE for stored routines and UNDO handlers; triggers have no `FOR EACH STATEMENT`
  (MySQL 8.0 itself also lacks the latter two).
- GIS gaps include geographic `ST_Area`, `ST_Length`, and `ST_Distance`,
  geographic buffers and overlays. Mixed-dimension overlays and further EPSG conversions may require [optional libraries](configuration.md#optional-spatial-libraries).

**Transactions and Storage**

- InnoDB gap/next-key/predicate locks under RR; use SERIALIZABLE table-level
  shared locks for no-insert-in-range semantics.
- `XA START ... JOIN/RESUME` and `XA END ... SUSPEND` return 1235.
  MySQL 8.0 recognizes these clauses without implementing branch join,
  resume, or suspension. [MySQL XA restrictions](https://dev.mysql.com/doc/refman/8.0/en/xa-restrictions.html)
- The MEMORY, CSV, ARCHIVE, MyISAM, and other physical engines for user tables are not implemented. `ENGINE=MyISAM` is a warned conversion to native storage, not MyISAM support; the other engine declarations return 1286. CSV-compatible display of system log tables does not mean CSV user tables can be created.
- InnoDB tablespace/redo/undo/data dictionary file compatibility, and the InnoDB plugin ABI.
- DDL, settings, and dedicated catalog views for TABLESPACE and RESOURCE GROUP return explicit not-supported errors; no name catalogs are maintained and no metadata-level placeholder operations are accepted. INNODB physical table file views still reflect actual storage.

**Protocol and Ecosystem**

- MySQL X Protocol, X DevAPI, and Document Store; `mysqlsh --sql` works with
  ordinary client capabilities when using the classic
  protocol — X mode is unavailable.
- Group Replication, NDB Cluster, the MySQL Router management protocol, and the MySQL Clone plugin.

**Replication**

- STATEMENT/MIXED formats as a binlog source.
- MINIMAL/NOBLOB row images and compressed transaction payloads as a binlog
  source. The source also emits full JSON after-images when
  `binlog_row_value_options=PARTIAL_JSON` is set.
- MySQL's LOGICAL_CLOCK and DATABASE scheduler selection. The optional wodenbase applier uses storage key dependencies.
  The corresponding `CHANGE REPLICATION SOURCE TO` options are accepted
  with warnings. `SOURCE_CONNECT_RETRY` does control reconnect backoff.

---

## 14. Version and Runtime

- **Product version** `1.1.5`. The MySQL handshake and SQL version string use the `8.0.46` compatibility baseline followed by the product version and build date.
- **Default port**: 8738; **pre-created database**: `test` (`DATABASE()` is NULL when the connection specifies no database, and unqualified table names report 1046); **default data directory**: `./data`.
- **Default account**: `'root'@'localhost'` / `root` (bootstrap only; changeable via `WB_ROOT_PASSWORD`);
  the local TCP loopback matches localhost, and no remote root account is created by default.
- **Default authentication plugin**: `caching_sha2_password`.
- **Default build**: `tls`, `fast-alloc` (mimalloc), and `zstd-compression`. The MySQL
  replica receiver and its client dependencies are included even with
  `--no-default-features`; tool binaries additionally need `--features tools`.

```bash
# Build the current source checkout (see the project README)
# cargo build --release --locked
# Add target/release to PATH, or invoke target/release/wodenbase directly
wodenbase --port 3307

# Or build and run a local Docker image; see docs/docker.md
# docker build -t wodenbase:local .
# docker run -d -p 127.0.0.1:3307:8738 wodenbase:local

# Smoke test
mysql -h127.0.0.1 -P3307 -uroot -proot test -e "SELECT 1"
```

JDBC: `jdbc:mysql://127.0.0.1:3307/test`.
The default `caching_sha2_password` plugin authenticates over TLS without an
`allowPublicKeyRetrieval` setting, including on the first connection after a
restart. Connector/J defaults to `sslMode=PREFERRED`, which negotiates TLS when
available without verifying server identity and permits plaintext fallback.
Use a trusted certificate and `sslMode=VERIFY_IDENTITY` for remote connections.
Startup configuration and TLS options are in [`configuration.md`](configuration.md).

---

## 15. Intentional Differences and Migration Notes

### Functions and Expressions

The following expression differences are retained:

- String vs. DECIMAL comparisons keep exact fixed-point semantics instead of simulating the precision loss of a DOUBLE conversion.
- Regex continues to use a resource-bounded automaton engine. Backreferences report explicit errors; Unicode case folding uses simple folding
  and does not promise ICU's multi-character full folding (for example `ss`/`ß`). This is the trade-off between resource controllability and full ICU compatibility.
- As in MySQL 8.0, a negative occurrence selects the first regex match; zero selects the first match in search functions and all matches in `REGEXP_REPLACE`. Position validation uses the full integer range rather than emulating 32-bit wraparound.
- `aes-*-ctr` remains a wodenbase extension.
- The base `utf8mb4_0900_ai_ci` of `WEIGHT_STRING` uses Unicode 9.0 DUCET primary weight data;
  legacy UTF-8 `_bin` emits three-byte code point weights. `utf8mb3_general_ci` and
  `utf8mb4_general_ci` use two-byte BMP primary weights, including non-ASCII characters.
  Unimplemented UCA versions/language tailoring rules explicitly return 1235.
- Unconstrained FLOAT text-protocol output preserves the stored f32 value when parsed as
  f64, instead of truncating it to six significant digits. Explicit fixed-decimal formatting,
  ZEROFILL, and character-assignment formatting retain their existing rules.
- AND/OR chains are balanced without changing operand evaluation order and have no separate
  fixed operator-count cap; memory, packet and syntax admission still apply. Scalar-expression
  depth is limited to 1,024; pure parentheses do not consume this semantic depth budget.
  Set-operation branches are stack-derived, clamped to 128–1,024: the default 8 MiB stack
  admits 128 with debug assertions and 1,024 in optimized builds. See [limits](limits.md#sql-language-limits).
  Stored procedures support `max_sp_recursion_depth=255` with governed stack growth.
- Error/warning texts are not guaranteed to match verbatim; diagnostic counts for the same class and the nullability/defaults of views/CTAS still differ — see the raw measured results.

### Metadata Lifecycle and Identifier Case

- User database and table names are normalized to ASCII lowercase and looked
  up case-insensitively. Column names and canonical system metadata names
  can retain their declared spelling.
  `@@global.lower_case_table_names` is fixed read-only at `1`, with no support for `0` (case-preserving and case-sensitive)
  or `2` modes. `CREATE DATABASE MyCaseDb` shows up as `mycasedb` in SHOW and information_schema.
  This policy is retained for cross-platform consistency and differs from MySQL's Linux default configuration; see the
  [MySQL system variable documentation](https://dev.mysql.com/doc/refman/8.0/en/server-system-variables.html#sysvar_lower_case_table_names).
  Migration tools must normalize database/table names with this target policy before comparing source object lists
  against SHOW or information_schema output, including uppercase names from Oracle-style sources.
  Setting `lower_case_table_names=0` is not a supported workaround.
- Cross-dialect schema migration must translate source expressions into supported target SQL and enforce the
  64-character constraint-name limit before submitting DDL. For example, translate an array membership CHECK
  into `CHECK (gender IN ('M', 'F'))`; malformed `ANY (ARRAY...)` expressions are rejected, never ignored.
  A naming generator can shorten long names and append a stable hash, checking for collisions in the target namespace.
  PostgreSQL partition children are separate source relations; wodenbase partitions are listed in
  `information_schema.PARTITIONS`, not exposed as independent tables. A migration tool must map that object model
  explicitly rather than verify source child-relation names as target tables.
  Preserve native vector dimensions in target DDL and verify `SHOW CREATE TABLE` or `information_schema.COLUMNS.COLUMN_TYPE`
  before loading data; a vector dimension mismatch is an error, not an implicit resize.
- After a table or view that a view depends on is dropped, wodenbase keeps an explicit invalidation marker and queries report 1356.
  Recreating a same-named table does not automatically restore the view; `CREATE OR REPLACE VIEW` must rebind explicitly.
  This policy prevents a new object with different semantics from taking over an old view merely because the name matches; the cost is incompatibility with MySQL's
  query-time dependency checking and same-name object recovery flow. This difference is retained and must not be read as implemented MySQL automatic recovery.
- Event runtime watermarks and scheduler-updated states persist but do not change the event definition version;
  a user-issued ALTER EVENT updates the definition version. The definition version deduplicates scheduled tasks and protects watermark write-back and post-completion DROP/DISABLE, preventing stale tasks from modifying a post-ALTER definition.

### Query Engine

- [Analytical extensions](analytical-queries.md) include GROUP BY ALL, GROUPING_ID, FILTER on selected aggregates, QUALIFY over named window results, FETCH FIRST, and WITHIN GROUP for JSON_ARRAYAGG and PERCENTILE_CONT. Inline ORDER BY in JSON_ARRAYAGG remains a syntax error.
- GROUP_CONCAT orders NULL keys according to the normal ORDER BY rules. MySQL 8.0.46 can place a NULL among zero-valued keys for some numeric expressions. For portable ordering, use an explicit discriminator such as `GROUP_CONCAT(id ORDER BY (v IS NOT NULL), v, id)`.
- With ONLY_FULL_GROUP_BY enabled, WITH ROLLUP does not extend functional dependencies from detail rows to subtotals. Use explicit aggregates or ANY_VALUE when an arbitrary representative is intended. A global set-operation ORDER BY binds only output names and positions. A subquery in a sort expression has its own scope.
- Exact division and AVG use the available intermediate fractional words. When output consumes the last available digit, there is no additional guard digit for rounding. This can alter a HAVING comparison at a precision boundary.

- `TIME` vs. string comparisons preserve operand microsecond precision instead of re-rounding the comparison constant to the stored column's fsp; time literals also compare as time values. Hence `TIME '10:00:00' = '10:00:00.000000'` is true. This keeps exact-value semantics and requires index, scan, and row-based/vectorized agreement.
- An UPDATE target table may also appear in a scalar subquery; non-correlated scalar subqueries in reports materialize before writes, avoiding the extra derived-table rewrites demanded by MySQL's 1093 restriction.
- `PI()` returns the double-precision value `3.141592653589793` and is not truncated to six decimals to match the display form.
- Native `ROLLUP(...)`, `CUBE(...)`, and `GROUPING SETS (...)` retain each explicit empty grouping set on empty input: `COUNT(*)` is zero and `SUM` is NULL. MySQL-compatible `GROUP BY ... WITH ROLLUP` returns no rows on empty input, matching MySQL 8.0. Constant expressions in window `PARTITION BY` and `ORDER BY` are accepted as values, without MySQL's ordinal restriction.
- In each query block, a bare `ORDER BY` name prefers a matching SELECT output, including a column projected by `a.*`. For example, `SELECT a.* FROM a JOIN b ON a.id = b.id ORDER BY id` sorts by `a.id` even inside a derived table. Names within sort expressions such as `ORDER BY id + 0` prefer the input columns, so this expression needs a qualifier when both inputs expose `id`.
- `ANY`/`ALL` subqueries may contain `ORDER BY` and `LIMIT`; these clauses are evaluated inside the subquery before the quantified comparison.
- `ENUM`/`SET` `MIN`/`MAX` use string ordering consistently across indexed and unindexed execution. They do not reproduce MySQL's plan-dependent ordinal shortcut. SET/string equality also keeps string comparison semantics across access paths; it does not reorder a comparison string such as `b,a` into the stored canonical `a,b`.
- Wide exact decimal multiplication retains intermediate digits before rounding the result to at most 30 fractional digits. Some large products therefore differ from MySQL's less precise intermediate arithmetic.
- String user variables retain their assignment collation across subsequent
  SET NAMES changes. STRCMP uses the resolved argument collation, including
  the connection collation for ordinary string literals.
- For DATE and DATETIME comparisons, a non-calendar string such as `'apple'`
  in a multi-item IN list produces a conversion warning and cannot match.
  In BETWEEN it sorts below valid dates. SQL NULL still propagates according
  to three-valued logic. Single literal equality and single-item IN retain
  error 1525. These rules avoid losing matches when a list includes a bad
  parameter. MySQL 8.0.46 can return NULL on the prepared path.
- Prepared statements use each execution's bound value types instead of retaining MySQL's type-freezing behavior across mixed-type executions. Temporal comparison parameters retain their declared comparison conversion; internal parameters used for correlated columns do not change column semantics.
- SQL and binary `PREPARE` reject missing ordinary tables and invalid SELECT/UPDATE/DELETE column references during preparation. Some grouping and execution-dependent validation remains deferred until `EXECUTE`, where invalid statements return explicit errors. Numeric-string LIMIT/OFFSET parameters are applied; negative limits return 1690 and floating-point bindings return 1210.
- `PAD_CHAR_TO_FULL_LENGTH` is unsupported and returns 1235 when assigned through `sql_mode`.
- Error codes and SQLSTATEs are aligned; messages keep wodenbase's clear descriptions and position hints and are not required to copy MySQL's text verbatim.
- `ONLY_FULL_GROUP_BY` is on by default; loose grouping requires explicitly removing it from the session `sql_mode`. In that explicit permissive mode, wodenbase also permits hidden grouped-row values in HAVING, consistently with loose SELECT and ORDER BY expressions. Primary-key and UNIQUE NOT NULL dependencies retain qualified table and alias identity; unsupported dependency proofs still return 1055. With `ONLY_FULL_GROUP_BY`, `DISTINCT` rejects ordering by unprojected source columns (3065). Removing that mode permits hidden sort keys, consistently with MySQL; duplicate rows with different hidden keys have unspecified representative ordering.
- A grouped or aggregate query ignores the output `ORDER BY` of a mergeable derived table in `FROM` or `JOIN`. An inner `LIMIT` or `OFFSET` still uses that ordering to select rows. This rule leaves materialization boundaries such as `DISTINCT`, grouping, window functions, set operations and `NO_MERGE` intact. In loose grouping, the row supplying a nonaggregated column remains unspecified. To select the latest row per key, use `ROW_NUMBER() OVER (PARTITION BY k ORDER BY created_at DESC, id DESC)` with a unique tie-breaker and filter for row number 1 in the outer query.
- B-tree `DESC` declarations are accepted and retained as metadata with a warning; physical keys use ascending encoding, and reverse scans or an explicit sort preserve query ordering. Mixed ASC/DESC declarations do not provide mixed-direction physical ordering.

- Explicit `ANALYZE TABLE ... UPDATE HISTOGRAM` snapshots inform supported range estimates. Equality estimates retain automatic frequency/sketch/zone-map evidence. Histograms remain snapshots until explicitly rebuilt; TRUNCATE discards them to avoid retaining a distribution for removed data. Mixed column requests return per-column status or Error rows, preserving successful columns.
- Partition conversion rejects both parents and children of foreign-key constraints before changing storage. `EXCHANGE PARTITION` requires matching physical generations and returns an explicit unsupported-feature error when physical relocation would be required. A damaged partition DDL journal stops startup because an EXCHANGE intent can be necessary to finish committed file moves; it is not always disposable cleanup metadata.

### Recycle Bin

➕ Persistent DROP TABLE, TRUNCATE TABLE and tables removed by DROP DATABASE enter the default-on [recycle bin](recycle-bin.md). Administrators can inspect retained data, restore it under an unused name, and purge it. Retention is best effort under disk pressure.

## Related Documentation

- [Product Feature Overview](feature-overview.md) — capability map and product boundaries
- [Startup Configuration](configuration.md) — configuration files, environment variables, and precedence
- [ALTER TABLE](statement/ddl/alter-table.md) — supported actions, algorithms, and locking boundaries
- [Hints](hints.md) — query hint syntax and behavior
- [DML RETURNING](dml-returning.md) — PostgreSQL 18-style extension semantics
- [Data Directory, Persistence, and Recovery](storage-format.md) — file roles, durability, and recovery boundaries
- [Metadata compatibility matrix](mysql80-metadata-compat-matrix.json) — machine-readable metadata compatibility matrix

Query attributes remain available for statement diagnostics. COM_QUERY and
COM_STMT_EXECUTE accept at most 64 attributes, with names of at most 256 UTF-8
bytes and a cumulative 64 KiB name/value wire budget. These limits are separate
from positional prepared-statement parameters; excess attributes return a
protocol error before allocating their values.

### Release audit follow-up: prepared values and replication identity

Uploaded `COM_STMT_SEND_LONG_DATA` parameter bytes take precedence over the
`COM_STMT_EXECUTE` NULL bitmap; a parameter without uploaded data still obeys
that bitmap. Inline `UNIQUE KEY` remains a nullable unique constraint and does
not implicitly create a primary key. Numeric-text conversion failures inside an
enforced CHECK report the named constraint violation; unrelated evaluation
failures retain their original diagnostics.

`CONCAT` and `CONCAT_WS` select the Unicode superset for compatible legacy and
Unicode operands, and their result-length bounds account for transcoding into
the selected result charset. MySQL replication requires a readable nonempty
source UUID for crash-safe row receipts, rejects invalid GTID sequence numbers
and missing TABLE_MAP events, and preserves binary-charset row values as bytes.
`SQL_AFTER_MTS_GAPS` stops at a transaction boundary even for anonymous source
transactions.

### Scalar conversions and regular expressions

See [MySQL 8.0 expression compatibility](configuration.md#mysql-80-expression-compatibility)
for the opt-in limits on Unix seconds, JSON text numbers, conditional
formatting and VARCHAR diagnostics. Date functions can parse colon-delimited
calendar fields with warning 4095. Clock functions interpret an untyped date
string as a numeric time prefix with warning 1292.

Regular expression functions accept a standalone positive lookahead
`(?=pattern)` with no captures and a statically bounded match of at most
256 bytes. It consumes zero characters. The next search advances by a
Unicode character after an empty match. General nested lookaround and
unbounded assertions remain unsupported.
