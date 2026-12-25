# `STOP WB REPLICATION`

## Description

Stops the native replica receiver.

## Syntax

```ebnf
<stop-wb-replication> ::= 'STOP WB REPLICATION'
```

## Behavior, Prerequisites, and Limitations

- Stopping preserves progress and the master endpoint, so replication can be started again later.
- On shutdown, the receiver attempts to flush and save its latest progress. STOP can succeed even if the final save fails. After START, check that `Durable_Applied_LSN` catches up.
- Use `Receiver_Running` to check whether the receiver has exited. `Last_Status` can still show the last connection message.

## Privileges, Results, and Operational Details

Requires `SYSTEM_VARIABLES_ADMIN`. STOP waits up to 10 seconds for the receiver to exit. A timeout returns an error. Wait for the old apply task to exit before changing roles or starting another receiver. The replica remains read-only.

## Examples

```sql
STOP WB REPLICATION;
```

## See Also

- [Replication and binlog index](README.md)
- [Native replication deployment](../../native-replication.md)
- [Syntax conventions](../syntax-conventions.md)
