# wodenbase 1.1.3

Released on December 21, 2026. See the
[official release](https://github.com/yzsind/wodenbase/releases/tag/v1.1.3)
for downloads. The release tag identifies source commit
[`1ac38410`](https://github.com/yzsind/wodenbase/commit/1ac384106cc8f1d8ae51b345c2d5c276aefa6d57).

These notes cover changes since [v1.1.2](release-notes-1.1.2.md) through
mainline commit [`45377630`](https://github.com/yzsind/wodenbase/commit/4537763032fd44464fe9adea914cb7c905d012d8),
plus the 1.1.3 version and release documentation updates. The MySQL
compatibility baseline remains **8.0.46**. See the
[source comparison](https://github.com/yzsind/wodenbase/compare/v1.1.2...v1.1.3).

This update improves selective joins, correlated subqueries, DISTINCT counts
and online table rebuilds. It also corrects SQL type and collation handling,
strengthens row-policy isolation, improves full-text and vector retrieval,
and fixes memory admission and interrupted-restore handling. Review the
[upgrade checklist](#moving-from-112-to-113) before switching an existing instance.

## Downloads

| Platform | GitHub | China download acceleration |
| --- | --- | --- |
| macOS Apple Silicon | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.3/wodenbase-1.1.3-macos-arm64.tar.gz) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.3/wodenbase-1.1.3-macos-arm64.tar.gz) |
| Linux x86_64 (glibc 2.17+) | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.3/wodenbase-1.1.3-linux-x86_64.tar.gz) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.3/wodenbase-1.1.3-linux-x86_64.tar.gz) |
| Linux ARM64 (glibc 2.17+) | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.3/wodenbase-1.1.3-linux-arm64.tar.gz) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.3/wodenbase-1.1.3-linux-arm64.tar.gz) |
| Windows x64 | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.3/wodenbase-1.1.3-windows-x86_64.zip) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.3/wodenbase-1.1.3-windows-x86_64.zip) |
| Build information | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.3/wodenbase-1.1.3-build-info.json) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.3/wodenbase-1.1.3-build-info.json) |
| SHA-256 checksums | [Download](https://github.com/yzsind/wodenbase/releases/download/v1.1.3/SHA256SUMS) | [Download](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.3/SHA256SUMS) |

Verify the selected archive against `SHA256SUMS` before extracting it.

## Query planning and execution

- Eligible correlated `EXISTS` and `NOT EXISTS` queries can use semi/anti
  joins when an inner table shadows an outer alias. References are resolved
  in their original query blocks before the rewrite. Uncertain bindings,
  unsafe conversions and expressions whose diagnostics or evaluation counts
  could change retain the existing path.
- Selective inner joins can filter a large preserved input before a left
  join even with `*` or `alias.*` projections. The cost comparison retains
  the written-order alternative, while output columns keep their original
  SQL order and visibility.
- Derived-table join estimates can use projected unique keys and complete
  grouping keys when detailed statistics are unavailable. A partial composite
  key is not treated as unique. Wide scans can reject definite-false rows
  using safe leading AND conditions before decoding remaining columns;
  survivors still receive the complete filter evaluation.
- Eligible single-column counts over DISTINCT derived tables can become
  `COUNT(DISTINCT ...)`. Scalar `COUNT(*)` can consume deduplicated rows
  without restoring order after spill, retaining the NULL representative.
  Proven unique numeric series and ordinality can skip redundant DISTINCT
  work; computed keys and joins do not inherit that proof.
- Dense signed-integer `INTERSECT` and `EXCEPT DISTINCT` can use bounded
  bitmap membership. Numeric recursive CTE projections gain batch evaluation,
  with ordered fallback for unsupported domains or errors.
- Range joins stream matches and can prune safe signed addition/subtraction
  domains using exact build keys before materializing pairs. Index fanout
  estimates account for equality prefixes and remaining range selectivity.
- Ordered index scans choose auxiliary Zone Map work using selectivity,
  heap-page cost and bounded samples of the actual index window. Exact index
  bounds can avoid redundant discovery. Unsafe or missing summaries retain
  conservative residual and MVCC checks.
- Ungrouped `SUM`, `AVG` and `COUNT` reuse filtered row positions. Dense
  signed-integer `IF` and searched `CASE` inputs can run in batches, with the
  general path retained for NULLs, mixed domains and short-circuit dependencies.

Implementation and workload evidence: [#386](https://github.com/yzsind/wodenbase/pull/386),
[#387](https://github.com/yzsind/wodenbase/pull/387),
[#389](https://github.com/yzsind/wodenbase/pull/389),
[#392](https://github.com/yzsind/wodenbase/pull/392),
[#393](https://github.com/yzsind/wodenbase/pull/393),
[#395](https://github.com/yzsind/wodenbase/pull/395) and
[#401](https://github.com/yzsind/wodenbase/pull/401).
Reported timings apply to the workloads, revisions and environments recorded
in those PRs; they do not establish a whole-database speedup.

## SQL values, JSON and routines

- BLOB assignments and comparisons preserve client-charset bytes through
  compiled execution, including wrapped expressions. Strict multi-column
  assignment failures retain statement atomicity.
- ENUM predicates use the stored declaration index, and SET predicates use
  the member bitmask. Empty SET values are false; SQL NULL remains unknown.
- DATE, DATETIME and TIMESTAMP list/range comparisons are consistent across
  literals, variables and prepared executions. For DATE/DATETIME, a
  non-calendar item in a multi-item IN list raises a conversion warning
  without hiding valid matches. In BETWEEN it sorts below valid dates.
  Single-literal equality and single-item IN retain error 1525; actual NULL
  inputs retain three-valued logic. Some invalid prepared temporal inputs
  intentionally differ from MySQL 8.0.46.
- YEAR/text comparisons retain the same domain across joins, materialized
  subqueries and projection. Window expressions over grouped results are
  bound before projection rewriting. Text comparisons involving `IF` use
  the combined branch type.
- JSON numeric strings contribute their numeric prefix to arithmetic and
  DOUBLE/DECIMAL casts. Trailing nonnumeric content reports warning 3156,
  and strict writes reject the conversion. DECIMAL retains exact prefix
  digits; `JSON_VALUE ... RETURNING` still follows its `ON ERROR` boundary.
- JSON temporal values convert consistently in floating-point arithmetic
  and unary minus, with warning 3156 and strict-write rejection. SQL strings
  used as JSON join keys remain JSON string scalars. `JSON_TYPE` returns
  `utf8mb4_bin` text.
- String user variables retain their assignment collation after `SET NAMES`.
  `STRCMP` uses the resolved argument collation, and joined queries validate
  explicit `COLLATE`. Compound `EXTRACT` units recognize midnight in a
  complete date string.
- Out-of-range negative floating operands in bitwise operations, `BIT_COUNT`
  and `ELT` return error 1690 instead of silently saturating during conversion.
- Each SQL statement in a procedure or event body gets a fresh
  `NOW()`/`UTC_TIMESTAMP()` clock, including loop-condition evaluations.
  Stored functions and triggers continue to share their invoking statement's
  clock.

The SQL audit fixes are described in
[#396](https://github.com/yzsind/wodenbase/pull/396) and
[#401](https://github.com/yzsind/wodenbase/pull/401).

## Full-text, vector and spatial retrieval

- Boolean full-text `~` terms adjust the relevance of positive candidates
  without introducing new matches or removing required matches. A query
  containing only soft-negative terms returns no rows; invalid `+~term`
  syntax is rejected.
- The default tokenizer keeps combining accents within words across indexing,
  query parsing, streaming and highlighting. Composed and decomposed spellings
  follow the indexed collation's accent and binary distinctions.
- HNSW bulk construction detects coordinate scales that would erase
  variation inside separated clusters. Bounded per-axis local statistics
  guide calibration and scan-code ranges; unsuitable or clipped values retain
  exact navigation where required. Query reranking still uses visible heap
  vectors for exact distances, while ANN candidate selection remains approximate.
- `MBROVERLAPS` handles mixed line/area and crossing-line bounding boxes.
  Boundary-only contact remains distinct from an interior overlap. Geometry
  parameters accept validated SRID+WKB in binary or character bindings even
  when their bytes also form valid UTF-8; ordinary text binding is unchanged.

See the retrieval fixes and their deterministic quality checks in
[#396](https://github.com/yzsind/wodenbase/pull/396).

## Online DDL and metadata

- Online COPY estimates pending replay work using index cost before requesting
  exclusive access and checks the queue again after admission. FULLTEXT,
  spatial, vector and multi-valued indexes can trigger an earlier catch-up
  pass; ordinary scalar B-tree tables retain their existing entry policy.
- Catch-up replay batches eligible non-unique local FULLTEXT and spatial
  inserts by private storage leaf. Retry preparation flushes changed leaves
  and groups their synchronization. Uniqueness checks, replay progress,
  publication decisions and WAL durability barriers remain enforced.
- The exclusive tail retains the **100,000-entry**, **16 MiB** and configured
  replay-time limits. After unsuccessful catch-up passes, COPY can still
  drain writes before publication. Lock waits, draining and synchronization
  can extend the total pause beyond the replay-time budget.
- Cold foreign-key metadata loading preserves the committed schema version
  after restart or descriptor eviction. `SHOW FULL TABLES`, table status
  and related queries no longer require a retry merely to reconstruct runtime
  relationships. Genuine concurrent DDL can still return error 1412 and
  invalidate prepared plans.
- Bulk B-tree builds correctly handle signed and unsigned integer maxima,
  including composite keys, without misclassifying valid ranges as empty
  and failing with error 1118.

See [#394](https://github.com/yzsind/wodenbase/pull/394),
[#391](https://github.com/yzsind/wodenbase/pull/391) and
[#397](https://github.com/yzsind/wodenbase/pull/397).

## Security, memory and recovery

- Row-level security policies remain attached to the effective identity of
  each view reference. DEFINER and INVOKER expansion no longer share cached
  plans across security identities, preserving tenant and account isolation.
- Connection failure logs use structured error identifiers rather than
  payload-bearing error text, preventing a misrouted handshake database value
  from exposing credential SQL in the server log. Client errors remain available.
- SELECT admission isolates dependency collection from earlier worker tasks.
  Repeated failed repreparation checks cancellation, yields and eventually
  returns error 1615 rather than spinning indefinitely.
- Memory admission separates the controlled allocation quota from allocator
  and runtime RSS. Small limits can admit connections and checkpoints when
  their allocations fit, while physical capacity checks, hard allocation
  limits and rollback reserves remain active.
- Server startup rejects an active or incomplete restore destination before
  creating database files, preserving resumption. A completed published
  recovery image remains usable when interruption leaves private workspace
  files behind. Invalid ownership journals are rejected.
- Binlog startup removes abandoned regular index-staging files only after
  validating and reconciling history. Unrelated paths and links are preserved;
  staging files do not authorize startup with a missing or corrupt history proof.
- WAL checksum failures remain fatal even for a final zero-filled frame
  that could contain an acknowledged commit or XA PREPARE. Added recovery
  checks verify that repeated refused startups preserve the damaged source.
  Recovery validation and durability requirements remain enforced.

See [#396](https://github.com/yzsind/wodenbase/pull/396),
[#397](https://github.com/yzsind/wodenbase/pull/397) and
[#398](https://github.com/yzsind/wodenbase/pull/398).

## MySQL protocol, replication and diagnostics

- Untyped prepared arithmetic exposes DOUBLE metadata, including integer
  bindings to `SELECT ? + ?`. Integer `DIV` retains exact arithmetic.
  `QUOTE` and character-set name functions expose text metadata.
- Session `Compression` status reports the negotiated transport and survives
  connection reset. It is available in session status and
  `performance_schema.session_status`, and is omitted from global status.
- With `sql_notes=0`, Note conditions consume neither retained diagnostic
  slots nor warning counts. Warning and Error conditions remain visible.
  Privilege checks return the appropriate scope-specific errors for delegation
  and RELOAD operations.
- `FLUSH TABLE` accepts the same forms as `FLUSH TABLES`.
  `ANALYZE LOCAL TABLE` and `ANALYZE NO_WRITE_TO_BINLOG TABLE` suppress that
  statement's binlog entry while retaining its implicit commit and the
  session's `sql_log_bin` setting.
- MySQL ROW/FULL replication filters ANALYZE targets, including histogram
  updates and drops, before resolving local tables. Maintenance on an excluded
  source-only table no longer stops SQL apply with a missing-table error.
- `EXPLAIN ANALYZE` keeps a projection visible when it owns fused lookup
  measurements, preserving elapsed time, row counts and loops.
- Connection reset/error cancellation and completed LOCAL INFILE uploads
  have additional regressions. Graceful TCP write half-close still preserves
  submitted commands and responses; it does not force transaction-lock
  release before completion or KILL.

The focused work in [#399](https://github.com/yzsind/wodenbase/pull/399) also
includes MySQL 8.4 comparisons; the product baseline remains **MySQL 8.0.46**.
See [#396](https://github.com/yzsind/wodenbase/pull/396) and
[#398](https://github.com/yzsind/wodenbase/pull/398) for replication and
connection-lifecycle fixes. Heap transaction semantics, including locks retained
after savepoint rollback, are unchanged.

## Validation and distribution

The release source passed [core CI](https://github.com/yzsind/wodenbase/actions/runs/50717635995),
[safety tests](https://github.com/yzsind/wodenbase/actions/runs/50717694644),
[cross-platform CLI checks](https://github.com/yzsind/wodenbase/actions/runs/50717697654) and the
[Windows PGO package workflow](https://github.com/yzsind/wodenbase/actions/runs/50717632326). The complete nextest run
passed **14,671 tests** across three shards, with
3 successful seed preparations and
0 selected tests skipped. The aggregate coverage audit passed.

All four extracted packages passed version, TLS, SQL type, transaction rollback,
online index, crash recovery and offline backup checks. Linux x86_64 and ARM64
also passed ELF ABI inspection and isolated glibc 2.17 runtime checks. ARM64
execution used QEMU user-mode emulation on the designated x86_64 build server.

Cross-version checks using the published 1.1.2 Linux binary and the packaged
1.1.3 binary passed crash recovery, backup restore, native replica seed/resume
and rejection of five incompatible or corrupt format cases. The downloadable
build information records the exact binaries and validation evidence.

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

## Moving from 1.1.2 to 1.1.3

The [recorded format versions](storage-format-versions.md) are unchanged from
v1.1.2, including catalog **80**, WAL **45**, backup bundle
**4** and native replication protocol **5**. No persistent-format conversion
is introduced by this update.

1. Complete pending DDL and recovery. Take and verify a full backup, keep
   the original binary, configuration and keys, and rehearse the upgrade
   on a separate copy before switching writers.
2. **Review application results and metadata.** The changes described above affect ENUM/SET
   truth values, temporal comparisons, JSON conversions, collations and grouped
   windows. Check applications that depended on the earlier results.
   Untyped prepared arithmetic such as `SELECT ? + ?` returns DOUBLE;
   use explicit integer or decimal casts where exact large sums are required.
3. **Check memory under representative load.** `memory_limit` continues to
   cap controlled SQL allocations. It is now evaluated independently from
   physical headroom, allowing a small quota below the process's runtime
   baseline when controlled allocations and OS headroom permit it. This does
   not make the setting a cap on total RSS.
4. **Plan for online COPY write drains.** Expensive indexes can cause an
   earlier catch-up pass. The existing final-replay limits and
   `DRAINING_WRITES` phase still apply, including with `LOCK=NONE`.
5. Stop the old instance cleanly before switching. Check `SELECT VERSION()`,
   representative reads and writes, replica progress and backup status.
   Keep the original instance stopped for rollback and reconcile writes
   made after cutover before returning to it.

For upgrades from 1.1.1 or earlier, also follow the
[1.1.2 checklist](release-notes-1.1.2.md#moving-from-111-to-112) and
[changing versions](changing-versions.md).
