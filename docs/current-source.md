# Current Source Changes

This checkout builds wodenbase **1.1.5**. See the
[1.1.5 release notes](release-notes-1.1.5.md) for new features, performance
improvements, fixes and upgrade checks since [1.1.4](release-notes-1.1.4.md).

The [official 1.1.5 release](https://github.com/yzsind/wodenbase/releases/tag/v1.1.5)
was published on December 24, 2026. Its
[distribution notes](release-notes-1.1.5.md#validation-and-distribution) describe
PGO builds, platform validation and download verification.
Physical compatibility is determined by the format versions below. For a
downloaded package, use the documentation at its matching Git tag.

## Physical compatibility

The current catalog is **80**. It records functional index
evaluation settings. Catalog 79 and older directories require logical export
with their matching binary and a fresh import. Check for conflicting functional
unique keys under the target settings before switching writers. See
[changing versions](changing-versions.md) and the earlier
[FULLTEXT migration](fulltext-search.md#storage-format-migration).

See the [generated registry](storage-format-versions.md) for all required
component versions. Unsupported data directories, physical backups and native
replication peers are rejected. Semantic views use format 3, and graph storage
uses format 2. Collation-key semantics 7 include `JSON_UNQUOTE` and `->>`
result derivation, native comparison weights, and virtual PAD SPACE ordering.
The directory fingerprint rejects earlier ordering semantics.

When formats are incompatible, create a fresh data directory and backup
repository and transfer logical schema and data. Recreate native replicas using
the destination build on both peers. For the earlier behavior of CJK keys and
PAD SPACE KEY partition routing, see the
[1.0.8 release notes](release-notes-1.0.8.md).

Keep the original binary, data and keys for recovery, and validate the transfer
before switching writers. See [changing versions](changing-versions.md) and the
[generated format registry](storage-format-versions.md). Release notes describe
the formats and migration requirements of their identified release.

Mainstream legacy comparison keys include latin1 byte ordering and GBK and
GB18030 Chinese weights. See [Character sets and collations](character-sets.md).

## SQL and retrieval

| Capability | Current behavior and reference |
| --- | --- |
| Partial indexes | `WHERE` predicates apply to B-tree, unique, FULLTEXT, SPATIAL, HNSW and IVF indexes. Membership and uniqueness are maintained by DML; query use requires an implication proof. [Guide](partial-indexes.md) |
| FULLTEXT search | [Full-text search](fulltext-search.md) includes per-index tokenizers, boolean groups, weights and proximity, two-pass query expansion, partition-local posting scans, execution diagnostics and extended consistency checks. |
| FULLTEXT corpus statistics | Persisted MVCC counters cover the complete visible corpus, including rows outside a partial index. Current-view cold scoring reads bounded counter shards; old snapshots and historical reads retain visible-text fallbacks. [Scoring](fulltext-search.md#transactional-scoring-statistics) |
| Joined UPDATE/DELETE | INNER/LEFT/RIGHT chains preserve each ON scope and skip NULL-padded write targets. Uncorrelated derived queries, including grouping and set operations, are read-only sources. [UPDATE](statement/dml/update.md), [DELETE](statement/dml/delete.md) |
| Online view replacement | Readers bind complete immutable definitions. A later statement can see a replacement even inside the same RR transaction. [ALTER VIEW](statement/ddl/alter-view.md) |
| Automatic Zone Maps | Scans preserve read-your-writes and snapshot visibility; missing or unsafe summaries fall back conservatively. [Guide](zone-maps.md) |
| HNSW memory use | Packed navigation edges, compact native payloads and reclaimable mapped buffers reduce navigation/build memory. Exact heap reranking and ANN recall boundaries still apply. [Index guide](vector-indexes.md) |

The default `sql_mode` includes `ONLY_FULL_GROUP_BY`, `STRICT_TRANS_TABLES`,
`NO_ZERO_IN_DATE`, `NO_ZERO_DATE`, `ERROR_FOR_DIVISION_BY_ZERO`, and
`NO_ENGINE_SUBSTITUTION`. `TEXT(M)` chooses its LOB tier using the effective
charset's maximum encoded width. See [data types](data-types.md).
Binary COLLATE inputs require a compatible charset or explicit conversion;
prepared executions validate their bound domains. Conditional numeric results,
year-0000 arithmetic, window positions and affected-row counts have documented
[intentional differences from MySQL](mysql80-compatibility.md#intentional-sql-differences).

## Credentials, recovery, and external calls

- Configuring a MySQL receiver channel enables `wb_replica_read_only` by
  default, including before START. STOP alone can leave the guard enabled.
  Channel passwords are plaintext metadata protected by ownership, private
  permissions and safe path handling. See [receiver setup](statement/replication/change-replication-source.md)
  and [security deployment](security-deployment.md).
- Native replication requires a shared protected `WB_REPL_AUTH_TOKEN` of
  16–4096 bytes, including on loopback; remote transport also requires mutual
  TLS. See [native replication](native-replication.md).
- Full backups capture persisted SQL variables at the full-base boundary.
  Later WAL does not reconstruct later SET PERSIST changes. Independent
  restores omit the original node identity and local binary-log history.
  See [backup scope](backup-and-recovery.md#1-capabilities-and-recovery-scope).
- Backup `gc` protects catalog-reachable objects even when their payload is
  damaged. Use `verify` to diagnose payloads and `prune` to change retention.
  See [repository maintenance](backup-and-recovery.md#13-recovery-planning-diagnostics-and-interruption-handling).
- AI call admission counts sibling and conditional calls before provider work
  when their inputs can be determined. ALTER AI MODEL configuration replaces
  the complete document and can only tighten capabilities. See
  [AI execution boundaries](ai.md#execution-boundaries).

Dated [performance reports](performance-comparison.md) retain their tested
revisions, settings and limitations.
