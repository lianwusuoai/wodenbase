# Replication and Binlog Management Statements

Use [MySQL binlog replication](../../mysql-migration.md) to bring changes from
a MySQL source into wodenbase. The receiver supports [parallel apply](../../configuration.md#parallel-mysql-replication)
with source-ordered commits. For a physical standby, follow the
[native two-node example](../../native-replication.md#local-two-node-rehearsal).

| Group | Statements |
| --- | --- |
| Binlog source | [STATUS](show-binary-log-status.md) · [LOGS](show-binary-logs.md) · [REPLICAS](show-replicas.md) · [FLUSH](flush-binary-logs.md) · [RESET](reset-binary-logs.md) · [EVENTS](show-binlog-events.md) · [PURGE](purge-binary-logs.md) |
| Legacy profiler compatibility | [SHOW PROFILES/PROFILE](show-profiles.md) |
| MySQL→wodenbase | [CHANGE SOURCE](change-replication-source.md) · [START](start-replica.md) · [STOP](stop-replica.md) · [RESET](reset-replica.md) · [STATUS](show-replica-status.md) · [RELAYLOG EVENTS](show-relaylog-events.md) · [RELAYLOG STATUS](show-relaylog-events.md#relay-backlog) |
| wodenbase→wodenbase status | [MASTER STATUS](show-wb-master-status.md) · [REPLICA STATUS](show-wb-replica-status.md) · [REPLICAS](show-wb-replicas.md) |
| wodenbase→wodenbase control | [CHANGE MASTER](change-wb-master.md) · [CHANGE SEQUENCE SYNC](change-wb-sequence-sync.md) · [START](start-wb-replication.md) · [STOP](stop-wb-replication.md) · [RESET](reset-wb-replication.md) |
| wodenbase role switching | [STOP WRITES](stop-master-writes.md) · [RESUME WRITES](resume-master-writes.md) · [PROMOTE](promote-to-master.md) · [DEMOTE](demote-to-replica.md) · [DROP REPLICA](drop-wb-replica.md) |

The MySQL→wodenbase receiver is included in every build; wodenbase→wodenbase uses a separate protocol v5, LSN, timeline, and slot, and is not mixed with MySQL binlog commands.

When wodenbase is the binlog source, each encoded event must fit the 1 GiB replication packet limit, including protocol framing. A transaction that would emit an oversized event fails before commit with error 1118. Large transactions may contain multiple events; one row image remains indivisible.

## Choosing and Observing Replication

MySQL channels require an existing snapshot and ROW/FULL-compatible source history; CHANGE SOURCE does not copy previously purged data. Native replication uses physical reseeding, persisted role state and WAL retention slots. Source file positions, native LSNs and slot acknowledgments are different coordinates.

MySQL SHOW commands need REPLICATION CLIENT, controls need REPLICATION_SLAVE_ADMIN. Native administration and SHOW require SYSTEM_VARIABLES_ADMIN; FORCE_RESYNC additionally requires SHUTDOWN. A successful START means a start request succeeded, not that the replica has caught up. Use the [native replica status](show-wb-replica-status.md) and [MySQL channel status](show-replica-status.md). Logical binlog file deletion and native WAL retention are separate operations. See [execution contracts](../execution-contracts.md) and [native deployment](../../native-replication.md).

## Upgrading a MySQL channel

The persisted channel directory uses format version 4. It identifies the active relay segments and the durable apply position. Earlier channel versions cannot be opened or overwritten with `START REPLICA` or `CHANGE REPLICATION SOURCE TO`. Both commands report error 1030 for an unsupported channel version. Keep the old directory and any pending relay data together.

Before switching versions, retain the upstream binary logs, stop the old receiver cleanly, and keep a recoverable copy of the old instance with its matching binary. Initialize the new receiver in a **separate data directory** from a consistent snapshot and its matching GTIDs or file position. A wodenbase source can provide a [full base for logical replication](../../backup-and-recovery.md#bootstrap-a-logical-replica). For an external MySQL source, load a consistent dataset with verified coordinates. [Configure the source](change-replication-source.md), start the receiver and verify both thread states, the executed position, and the data before switching traffic.

Use `SHOW RELAYLOG STATUS` to check retained segments, pending bytes, the negotiated compression algorithm, and the actual apply width. [Receiver resource settings](../../configuration-resources.md) control the target segment size and worker limit. The default of one worker keeps serial apply and grouped WAL synchronization.
