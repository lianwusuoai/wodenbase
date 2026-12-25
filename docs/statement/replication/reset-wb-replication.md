# `RESET WB REPLICATION`

## Description

Stops the native receiver and clears its progress, stored source endpoint, and resync marker. The node keeps its role. A physical replica remains read-only.

## Syntax

```ebnf
<reset-wb-replication> ::= 'RESET WB REPLICATION'
```

## Behavior, Prerequisites, and Limitations

- A master rejects RESET. On a replica, RESET leaves the data in place and keeps the event scheduler disabled. Only an explicit [promotion](promote-to-master.md) can make the replica writable.
- To pause replication and keep the endpoint and progress, use [STOP WB REPLICATION](stop-wb-replication.md) alone.
- To keep an existing replica detached after RESET, remove `WB_REPL_MASTER_HOST` and any equivalent startup source setting before restarting. With a source configured and progress missing, startup can replace local data with a new base backup, even with `WB_REPL_AUTO_START=OFF`.

## Privileges, Results, and Operational Details

Requires `SYSTEM_VARIABLES_ADMIN`. A subsequent [CHANGE WB MASTER TO](change-wb-master.md) marks the replica for a new base backup. RESET leaves the old master's retention slot intact. Manage that slot separately.

## Examples

```sql
STOP WB REPLICATION;
RESET WB REPLICATION;
```

## See Also

- [Replication and binlog index](README.md)
- [Native replication deployment](../../native-replication.md)
- [Syntax conventions](../syntax-conventions.md)
