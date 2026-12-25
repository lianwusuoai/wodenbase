# `STOP MASTER WRITES`

## Description

Freezes new writes on the native master, waits for active writers to drain, and returns the fence LSN/token.

## Syntax

```ebnf
<stop-master-writes> ::= 'STOP MASTER WRITES'
                         [ 'WAIT' <seconds> ]
```

## Behavior, Prerequisites, and Limitations

- Allowed only on a master; WAIT defaults to 30 seconds with a range of 1..3600.
- On success it checkpoints and returns Fence_LSN, Timeline_ID, and Fence_Token for use by a planned PROMOTE.
- The master persists a provisional fence before draining writers. Require a successful STOP result before promotion or demotion. Resolve the blockers and obtain a fresh fence.
- If persisting the provisional fence fails, the running master clears its write freeze, even on a repeated STOP. Keep application writes blocked externally and check the master's state before proceeding.

## Privileges, Results, and Operational Details

Requires `SYSTEM_VARIABLES_ADMIN` on the native master. Record `Fence_LSN` (BIGINT), `Timeline_ID` and `Fence_Token` (strings) together. A timeout or `KILL QUERY` during the wait leaves the provisional fence in place. To cancel a switch, use [RESUME MASTER WRITES](resume-master-writes.md) only while the old master remains the sole writer. See [planned switchover](../../native-replication.md#planned-switchover).

## Examples

```sql
STOP MASTER WRITES WAIT 60;
```

## See Also

- [Replication and binlog index](README.md)
- [Native replication deployment](../../native-replication.md)
- [Syntax conventions](../syntax-conventions.md)
