# `START WB REPLICATION`

## Description

Starts the native replica receiver/apply pipeline.

## Syntax

```ebnf
<start-wb-replication> ::= 'START WB REPLICATION' [ 'FORCE_RESYNC' ]
```

## Behavior, Prerequisites, and Limitations

- The node must be a replica with a configured master endpoint and valid transport security settings.
- A plain START refuses to resume when a resync marker exists; repeated starts are idempotent.
- `FORCE_RESYNC` requires `SYSTEM_VARIABLES_ADMIN`, `SHUTDOWN` and in-process RESTART support with `WB_RESTART_DISABLE` off. The replica probes the source with a 10-second timeout. If the probe fails, the command returns an error before writing a new resync marker or disconnecting clients.
- After a successful probe the replica records a resync marker and requests a controlled restart. This disconnects clients and replaces local data with a staged base backup. SQL remains unavailable until seeding completes.
- Bootstrap stops on a permanent handshake rejection. For transient failures the retry delay starts at `WB_REPL_RECONNECT_MS` (clamped to 100 ms through 30 s) and doubles up to 30 s. Exhausting `WB_REPL_BOOTSTRAP_MAX_ATTEMPTS` ends startup. The default is 10 attempts, and 0 allows unlimited retries.
- With `WB_REPL_AUTO_START=OFF`, issue a plain START after bootstrap to begin incremental replay.

## Privileges, Results, and Operational Details

A plain START requires `SYSTEM_VARIABLES_ADMIN`. Success means the receiver has started or was already running. Check [SHOW WB REPLICA STATUS](status-fields.md#show-wb-replica-status) for a resync request or connection error. Wait for `Durable_Applied_LSN` to reach the desired source position before starting a fresh read statement or transaction.

## Examples

```sql
START WB REPLICATION;
```

## See Also

- [Replication and binlog index](README.md)
- [Native replication deployment](../../native-replication.md)
- [Syntax conventions](../syntax-conventions.md)
