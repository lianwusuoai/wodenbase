# `DEMOTE TO REPLICA`

## Description

Demotes a frozen native master and makes it follow a new master.

## Syntax

```ebnf
<demote> ::= 'DEMOTE TO REPLICA'
             'WITH MASTER' [ '=' ] <string-literal>
```

## Behavior, Prerequisites, and Limitations

- Require a successful `STOP MASTER WRITES` on the old master and confirm the new master before demotion. A timed-out STOP can leave a provisional fence while writers are still active.
- Check the old master's `Durable_LSN` against its fence. DEMOTE refuses to proceed if durable WAL has advanced beyond that point, including during restart recovery.
- The MASTER value must be host:port; the switch stops the master service, persists the new role, and starts the receiver.

## Privileges, Results, and Operational Details

Requires `SYSTEM_VARIABLES_ADMIN` on a frozen master. The endpoint accepts host:port and bracketed IPv6, for example `[::1]:3316`. Verify `Role`, `Receiver_Running`, `Resync_Required`, `Last_Status` and replay progress after the change. An incompatible history or missing WAL can require a new base backup. Keep the old node isolated if the switch fails. See [planned switchover](../../native-replication.md#planned-switchover).

## Examples

```sql
DEMOTE TO REPLICA WITH MASTER='new-primary.example:3317';
```

## See Also

- [Replication and binlog index](README.md)
- [Native replication deployment](../../native-replication.md)
- [Syntax conventions](../syntax-conventions.md)
