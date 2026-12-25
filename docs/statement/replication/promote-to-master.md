# `PROMOTE TO MASTER`

## Description

Promotes a standalone node, or a native replica that has caught up and is safely fenced, to master.

## Syntax

```ebnf
<promote> ::= 'PROMOTE TO MASTER'
              [ 'AT LSN' <unsigned-integer>
                'FENCE_TOKEN' '=' <string-literal>
                'WAIT' <seconds>
              | 'FORCE FENCED' ]
              [ 'SEQUENCE_SYNC_EPOCH' '=' <positive-integer> ]
```

## Behavior, Prerequisites, and Limitations

- A standalone node accepts only a bare PROMOTE; a replica must provide planned-switch parameters or an explicit FORCE FENCED.
- Planned mode checks the replica's cached source freeze flag, token hash, fence LSN, progress timestamp and durable-applied position. WAIT accepts 1 through 3600 seconds. Coordinate one candidate externally. The token does not grant exclusive ownership.
- After a new base backup, verify incremental replay before either form of replica promotion. See the [switchover checks](../../native-replication.md#planned-switchover).
- Use `FORCE FENCED` only after externally isolating the old master. Unreplicated changes can be lost.
- Active read snapshots block promotion. The engine stops the receiver, applies the remaining local WAL and rolls back unfinished source transactions while preserving prepared XA branches. Apply or rollback errors can block promotion.
- A failed promotion can leave the receiver stopped, including when the sequence epoch check fails. Inspect `Role`, `Receiver_Running` and `Last_Status` before retrying.
- The epoch suffix must be the final token, written `SEQUENCE_SYNC_EPOCH=N` without spaces around `=`.
- When sequence synchronization uses `remote_apply`, append the operator-confirmed current `SEQUENCE_SYNC_EPOCH=N` after the other parameters. Missing or mismatched epochs return 50030 (`WB_ER_ROLE_CHANGE_BLOCKED`). The supplied epoch must be a positive integer and match the persisted configuration even if the local policy does not require remote_apply.
- A promoted replica may have no eligible remote candidate left; new strict reservation windows then fail until a replacement candidate is configured and caught up. External fencing and retained configuration epochs remain operational requirements. See [CHANGE WB SEQUENCE SYNC TO](change-wb-sequence-sync.md).

## Privileges, Results, and Operational Details

Requires SYSTEM_VARIABLES_ADMIN. Record the timeline and use the fence LSN and token from the same successful STOP. Wait for `Durable_Applied_LSN` to reach that LSN. Discard the token if the old master resumes writes. A pending promotion must finish before changing endpoints.

FORCE FENCED asserts external isolation and can lose unreplicated data. It provides neither consensus election nor MySQL downstream GTID/file continuity. The optional sequence epoch is the retained reservation-config epoch, not Role Epoch. See [full planned procedure](../../native-replication.md#planned-switchover).

## Examples

```sql
PROMOTE TO MASTER AT LSN 481516
FENCE_TOKEN='550e8400-e29b-41d4-a716-446655440000'
WAIT 60;
```

For `remote_apply` with a confirmed current epoch of 2, the suffix is required:

```sql
PROMOTE TO MASTER FORCE FENCED SEQUENCE_SYNC_EPOCH=2;
```

Replace 2 with the persisted epoch confirmed by operations, and use FORCE FENCED
only after isolating the old master externally. For planned switchover, append
the same suffix after WAIT instead.

## See Also

- [Replication and binlog index](README.md)
- [Native replication deployment](../../native-replication.md)
- [Syntax conventions](../syntax-conventions.md)
