# Changing wodenbase Versions

Check the [physical format versions](storage-format-versions.md) before
changing binaries. Incompatible formats require logical transfer into a fresh
data directory and backup repository, with native replicas recreated using
the destination build.

The [1.1.5 upgrade checklist](release-notes-1.1.5.md#moving-from-114-to-115)
covers strict WAL synchronization settings, Unix directory permissions,
corrected SQL conversions and persisted expressions, metadata and multi-channel
replication controls. Recorded physical format versions match 1.1.4.

The [1.1.4 upgrade checklist](release-notes-1.1.4.md#moving-from-113-to-114)
covers persisted expression validation and escaped MySQL replication filters.
The recorded formats match 1.1.3.

The [1.1.3 upgrade checklist](release-notes-1.1.3.md#moving-from-112-to-113)
covers changes to SQL results and metadata, memory admission and online COPY.
The recorded persistent formats match 1.1.2.

The [1.1.2 upgrade checklist](release-notes-1.1.2.md#moving-from-111-to-112)
covers disk reserves, SQL memory limits, online COPY and checks for JSON
and stored expressions. The recorded format versions match 1.1.1.

The [1.1.1 upgrade checklist](release-notes-1.1.1.md#moving-from-110-to-111)
covers changes to replication defaults, persisted settings and rollback.
The recorded formats match 1.1.0. Binaries from 1.1.0 and earlier cannot
use tables created with the collations introduced in 1.1.1.

## Jieba FULLTEXT indexes

The catalog stores a per-index version for [Jieba segmentation](fulltext-search.md#jieba-chinese-segmentation).
Version 1 binds the dictionary fingerprint, segmentation algorithm, HMM and
posting order for the default search mode. Version 2 uses identical postings
with `query_mode='primary'`. Both versions can be opened by this build.
Version 3 (search) and version 4 (primary) persist a
[versioned dictionary](fulltext-search.md#jieba-dictionaries-and-online-rebuilds).
Existing v1 and v2 indexes keep their settings until a dictionary is explicitly
assigned. A dictionary reset retains rollback history and therefore still
requires a v3/v4-capable binary. Recreate the index without any dictionary
settings before moving back to a v1/v2 build. A v1-only build rejects v2
indexes. To switch query modes, drop and recreate the affected index.
The posting layout and the global catalog version are unchanged.
Existing default, mixed and ngram indexes require no rebuild for this feature.

Use a compatible binary on every physical replica and restore target before
creating a Jieba index. Older binaries reject the parser. This build rejects
unversioned development Jieba indexes and unsupported tokenizer versions.
Before downgrading, remove affected indexes with the compatible build and
verify a clean reopen on a copy, or transfer the data logically without
those indexes. For a change in tokenizer semantics, drop the old indexes
with the source build, recreate them with the target build and run
`CHECK TABLE ... EXTENDED`. Retain the source backup and matching binary.
Physical restore does not retokenize existing rows.

## Persisted expression migration

The corrected FLOAT/temporal DECIMAL conversions, fractional date arithmetic,
UTF16/UTF32 CHAR decoding and year-zero week calculation can change persisted
expression keys, generated values or partition membership. On each persistent
open, the server checks affected tables against recovered rows before serving
queries. It checks generated values, enforced constraints,
partition placement and public index contents as applicable. Affected tables
can take longer to open. A schema using a corrected expression can pass when
its existing data agrees with the current computation.

Use SHOW CREATE TABLE to identify the following expressions in functional
and partial indexes, generated columns, enforced CHECK constraints and
partition or subpartition definitions.

- CAST AS DECIMAL
- DATE_ADD, DATE_SUB, ADDDATE, SUBDATE or TIMESTAMPADD
- YEARWEEK
- CHAR USING ucs2, utf16, utf16le or utf32
- a DECIMAL generated column that depends on FLOAT.

Rehearse the upgrade on a copy. If validation fails, prepare a clean copy
with the original binary. If only indexes are affected, save their definitions
and creation settings, drop them with the original build, upgrade, and recreate
them with the new build. Check uniqueness and run CHECK TABLE EXTENDED before cutover.
For affected generated columns, CHECK constraints or partitioning, export base
columns with the source binary and reload into a fresh destination schema so
generated values, constraints, keys and partition membership are computed by
the corrected kernels. Ordinary stored numeric values are not rewritten.

The [WAL recovery checks](wal-durability.md) keep the released storage
format and native replication version map. They require no control feature
or upgrade marker. Physical compatibility does not make older expression
kernels safe for keys built with the corrected semantics. Keep peers using
these expressions on matching builds. To roll back affected objects, use a
verified pre-upgrade backup and transfer later changes logically.

Stop MySQL replication channels with the original build before upgrading.
Before restarting them with the new build, re-enter escaped
`REPLICATE_WILD_DO_TABLE` and `REPLICATE_WILD_IGNORE_TABLE` options with the new
build. Older configurations can retain an extra layer of SQL literal escapes;
existing patterns are not guessed or rewritten automatically. Stop the channel,
apply its intended options, inspect SHOW REPLICA STATUS and verify representative
tables before resuming. Re-seed if earlier filtering omitted required data.

The current catalog is version 80. It stores the creation settings
for [functional indexes](statement/ddl/create-index.md). For catalog 79 or earlier, use the
matching source binary to export logically. Before creating each functional
unique index in a fresh directory, check for duplicate non-NULL keys using the
target time zone, week mode, collation and SQL settings. Resolve conflicts
before switching writers. Run [CHECK TABLE ... EXTENDED](statement/admin/check-table.md)
on the imported tables and compare row counts and application totals. Preserve
the original directory and binary for rollback. A physical copy retains the old
format.

The current collation-key semantics version is 7. JSON_UNQUOTE and
`->>` now derive `utf8mb4_bin` results independently of their inputs and session.
Version 7 also includes exact mainstream native and ASCII weights and virtual
PAD SPACE ordering. Functional keys and partial-index membership can depend on
these semantics;
directories, physical backups and native replication peers using the preceding
semantics are rejected. Transfer logical schema and data into a fresh directory.

Catalog version 79 introduced FULLTEXT changes. FULLTEXT uses lossless counter
keys, segmented position lists and per-index tokenizer settings. Directories
with catalog 78 or earlier are rejected even if they contain no FULLTEXT
indexes. Export with the matching source binary and import into a fresh
directory. Recreate physical backups and native replicas with the new build.
See [FULLTEXT migration](fulltext-search.md#storage-format-migration).

The vector state format is version 3. Index definitions
persist the build population, calibration exceptions and initial raw-record
state. The core format fingerprint changes for every data directory,
including directories without vector indexes. Use a compatible source
binary for logical export, load into a fresh directory, and create new
physical backups and replicas with the destination build. The old directory
cannot be upgraded by running an index rebuild with the new binary.

Local DROP, TRUNCATE and partition DDL files use journal version 1.
Before changing builds, finish outstanding DDL and recovery using the build
that wrote the files. The server refuses recovery from an unversioned or
unknown journal. Keep the original directory intact if startup fails and
use the matching build to complete recovery. Deleting a pending journal
can lose the only record of an unfinished operation.

Verify physical format compatibility before reusing data. Pin a release archive
and its checksum or an image digest to identify a recoverable deployment.
Use the [format registry](storage-format-versions.md) from the matching Git tag
when operating a release.

Recorded physical format versions are unchanged from 1.0.7 to 1.0.8, but CJK
binary key encoding and PAD SPACE KEY partition routing change. Unchanged
markers do not establish compatibility: use logical transfer into a fresh
directory for affected data, or the whole database if its scope cannot be
established as unaffected. Physical restore and native reseeding do not
rebuild those semantics. Review the workload priority defaults. See the
[1.0.8 release notes](release-notes-1.0.8.md#moving-from-107-to-108).

Use the logical-transfer path below when moving from 1.0.6 to 1.0.7 because
catalog and WAL formats advance from 75/43 to 76/44. Unchanged backup container
and native replication protocol versions do not make the physical contents
compatible. See the
[1.0.7 release notes](release-notes-1.0.7.md#moving-from-106-to-107).

Moving from 1.0.5 to 1.0.6 also requires logical transfer because
storage control, semantic views, collation keys, and physical
transfer formats changed. See the
[1.0.6 release notes](release-notes-1.0.6.md#moving-from-105-to-106) for versions
and migration requirements. Moving from 1.0.4 to 1.0.5 also requires logical
transfer because the WAL and B-tree formats changed; see the
[1.0.5 release notes](release-notes-1.0.5.md#moving-from-104-to-105) for format
versions and graph migration, and the
[1.0.4 release notes](release-notes-1.0.4.md#moving-from-103-to-104) for the
previous migration.

## Choose a path

| Change | Supported approach |
| --- | --- |
| Compatible physical formats | Stop cleanly, preserve a full backup and keys, then reopen with the compatible binary and validate |
| Incompatible physical formats | Start a fresh directory and reload logical schema/data whose SQL and types the destination supports |
| Physical backup restore | Use a binary compatible with that backup's formats; this is not a format-conversion tool |
| Native replica replacement | Peers must match physical formats; reseeding is not cross-format migration |

## Rehearsal and cutover

1. Record SELECT VERSION(), executable or image checksum, configuration, session
   SQL modes, persisted globals, keys and the source format registry.
2. Rehearse a verified physical backup restore with the original compatible
   binary. Keep the old binary and protected keys available.
3. Export logical definitions and data while the source is quiescent. Use the
   client/driver to preserve unsigned integers, DECIMAL, bytes, temporal values,
   JSON, geometry and native vectors. Table-by-table SELECT/INSERT is a supported
   building block; there is no universal cross-version logical export command
   that promises every native feature. Inspect SHOW CREATE results and recreate
   users/grants, routines, events and policies deliberately.
4. Load into an independent fresh directory with the new binary. Reconcile
   counts, primary-key ranges and deterministic content digests, then run
   representative SQL, transactions, indexes and permission checks. Never reuse
   an incompatible source directory or edit format markers.
5. For final cutover, stop application writes, repeat or finish the consistent
   transfer, validate and switch the application endpoint. Enable scheduled events
   on only the intended writer. Keep the original instance stopped and preserved.

If acceptance fails before new writes, switch back to the unchanged old instance.
Once the new instance accepts writes, returning to the old copy loses those new
writes unless an independently validated reconciliation path exists. Native WAL
and physical backup cannot supply a cross-format rollback bridge. Zero-downtime
upgrade and automatic downgrade are not supported; plan the rollback path before
switching writes.

See [MySQL migration](mysql-migration.md), [backup](backup-and-recovery.md) and
[storage recovery](storage-format.md).
