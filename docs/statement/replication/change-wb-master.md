# `CHANGE WB MASTER TO`

## Description

Configures the master endpoint of a native replica.

## Syntax

```ebnf
<change-wb-master> ::= 'CHANGE WB MASTER TO'
                         'HOST' '=' <string-literal>
                         [ ',' 'PORT' '=' <unsigned-integer> ]
```

## Behavior, Prerequisites, and Limitations

- Stop the receiver with `STOP WB REPLICATION` before changing the endpoint. The stored endpoint takes precedence over the startup source. Startup settings still control transport security.
- Finish open write transactions before converting a standalone node. The change immediately enables replica write protection.
- A standalone node or a replica without an endpoint (including after RESET) requires a new base backup. The command records a resync marker. A restart with a source configured can replace local data.
- A replica with an existing endpoint keeps its progress. If no resync marker exists, use `START WB REPLICATION` to attempt a resume. The source checks the cluster, timeline and available WAL during the handshake.
- A master must use [DEMOTE TO REPLICA](demote-to-replica.md).

## Privileges, Results, and Operational Details

Requires global `SYSTEM_VARIABLES_ADMIN`. HOST is required. PORT defaults to the configured native replication port (3316 by default), independent of the SQL listener.

Check `Resync_Required`, `Last_Status` and `Durable_Applied_LSN` in [SHOW WB REPLICA STATUS](status-fields.md#show-wb-replica-status) after START. The source can reject a resume after START returns. Use [START WB REPLICATION FORCE_RESYNC](start-wb-replication.md) only after verifying the source and accepting replacement of local data.

## Examples

```sql
STOP WB REPLICATION;
CHANGE WB MASTER TO HOST='db-primary.example', PORT=3317;
```

## See Also

- [Replication and binlog index](README.md)
- [Native replication deployment](../../native-replication.md)
- [Syntax conventions](../syntax-conventions.md)
