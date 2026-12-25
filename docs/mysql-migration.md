# Migrating from MySQL 8.0

Keep your MySQL client libraries and migrate in stages. Start with the
[driver examples](../examples/README.md), then run representative queries and
transactions from your application against a test instance. Use the
[compatibility reference](mysql80-compatibility.md) to check results,
metadata, warnings and concurrency behavior.

Choose a transfer method based on how long the source can pause writes.

- **Planned downtime.** Keep source writers stopped through export, import
  and validation. If the snapshot includes all final changes, skip the
  replication channel and its shutdown commands.
- **Shorter cutover.** Load a consistent snapshot and use the built-in
  MySQL receiver to replay later ROW/FULL changes. [Parallel apply](configuration.md#parallel-mysql-replication)
  can help independent transactions catch up. Freeze source writes again for
  final validation and cutover.

wodenbase stores data in its native heap format. Export schema and typed data
from MySQL into a fresh wodenbase directory. InnoDB directories and MySQL
physical backups require their original engine for reading. READ COMMITTED is
the default isolation level. REPEATABLE READ uses snapshot isolation, with
the concurrency rules described in [MVCC and locking](mvcc-and-locking.md).

## Preflight

Inventory tables, partitions, generated columns, character sets, collations,
constraints, routines, triggers, events, accounts and grants. Reject or adapt
unsupported TABLESPACE, RESOURCE GROUP, plugin and engine features before import.
Check unsigned/DECIMAL precision, zero dates, TIMESTAMP ranges, JSON semantics and
case-sensitive application assumptions. Disable destination scheduled events
while loading and ensure no independent destination writers are active.

## Consistent initial data

For an offline migration, stop all source writers, including jobs, scheduled
events and DDL. Keep them stopped until the target passes validation.

For replication, first configure `binlog_format=ROW` and `binlog_row_image=FULL`
on MySQL. Existing sessions must also use those settings. Pause all writers,
take the snapshot and record `SHOW MASTER STATUS` and GTID state at the same
boundary. Retain all subsequent logs until the receiver has applied them.

Export SHOW CREATE definitions and typed table data with a driver, then apply
reviewed definitions and parameterized INSERTs on wodenbase. Keep exact numerics and
binary values lossless. Load referenced tables before dependent ones. Import
stored programs with whole-statement API requests (DELIMITER is a client command).
Prevent trigger side effects from duplicating already-exported rows: install
triggers after loading data. Install routines, events, users/grants and RLS only
with reviewed semantics. Native features require separate handling.

If you use `mysqldump`, inspect its GTID, lock, tablespace, definer and
session-setting statements. Test the exact file on a disposable target and
resolve any import errors before cutover.

For an online snapshot, use tooling that establishes a consistent snapshot and
matching binlog/GTID coordinate, including DDL coordination. Separate SELECTs
under wodenbase's RC or arbitrary source queries plus a later status read do not form
such a snapshot. If that coordination is unavailable, use the stopped-writer path.

## Continue from the captured coordinate

For an offline migration, go directly to [validation](#validate-and-switch).

After loading the complete snapshot, configure a dedicated source replication
account and secure transport. Use the real captured file and position:

```sql
CHANGE REPLICATION SOURCE TO
  SOURCE_HOST='mysql.example', SOURCE_PORT=3306,
  SOURCE_USER='repl', SOURCE_PASSWORD='replace-with-protected-credential',
  SOURCE_LOG_FILE='binlog.000123', SOURCE_LOG_POS=456,
  SOURCE_SSL_MODE='VERIFY_IDENTITY', SOURCE_SSL_CA='/etc/wodenbase/source-ca.pem'
FOR CHANNEL 'migration';
START REPLICA FOR CHANNEL 'migration';
SHOW REPLICA STATUS FOR CHANNEL 'migration';
```

The filename/position are illustrative; never use them or the first available log
as a substitute for the snapshot boundary. GTID auto-position also requires the
correct imported executed state, not just SOURCE_AUTO_POSITION=1. See
[receiver configuration](statement/replication/change-replication-source.md).
Configuring the channel enables `wb_replica_read_only` by default, before
START; finish local snapshot loading before this step. This guard also affects
root. Treat its saved source password as plaintext credential material: keep
channel paths and backup copies private to the server account, as described in
the [security guide](security-deployment.md).
Resume source writes only after its subsequent history is retained and the
snapshot boundary is fixed. Inspect both receiver and applier errors. Replication
SQL success alone does not mean data is caught up.

## Validate and switch

For a replicated migration, stop source writers again, capture the final source
coordinate and wait until wodenbase applies it. For an offline migration, keep
the source frozen. Compare counts, key ranges and canonical ordered content digests
at this common boundary. Include multilingual text, bytes, exact DECIMAL, temporal
precision, JSON, foreign keys and application transactions. Test imported
routines, triggers and events separately during rehearsal. Run events on only
one writer. For an offline migration, switch application connections after
validation and retain the source for [rollback](#rollback).

### Finish a replicated cutover

Stop the receiver at the validated boundary. While the read-only guard is
active, `CALL` is available for procedures the server can verify as read-only.
The guard blocks writes and dynamic SQL inside routines. Check that all
receiver IO and SQL threads have stopped before disabling the guard.

```sql
STOP REPLICA FOR CHANNEL 'migration';
SHOW REPLICA STATUS FOR CHANNEL 'migration';
SET GLOBAL wb_replica_read_only = OFF;
```

`STOP REPLICA` alone can leave `@@GLOBAL.wb_replica_read_only` enabled.
`START REPLICA` enables it again by default. Finish or roll back local write
transactions before resuming replication.

Preserve the final status. Before allowing independent destination writes,
configure `skip_replica_start=ON` for subsequent starts if retaining the channel,
or remove the channel after recording recovery coordinates. This keeps a
restart from replaying source changes over local writes. Switch application
connections only after validation.

### Rollback

Keep the frozen source until acceptance. Before destination writes, rollback can
return clients to that unchanged source. After destination writes, it requires
reconciliation or a separately validated reverse replication plan. Never assume
native features, RLS or vector values can flow to stock MySQL. See
[version changes](changing-versions.md) and [replication boundaries](mysql80-compatibility.md#10-replication).
