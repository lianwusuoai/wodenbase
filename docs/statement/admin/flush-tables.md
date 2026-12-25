# `FLUSH TABLES`

## Description

Flushes dirty pages globally. `FLUSH TABLE` and `FLUSH TABLES` accept the same optional table list and lock clauses.

## Syntax

```ebnf
<flush-tables> ::= 'FLUSH' [ 'LOCAL' | 'NO_WRITE_TO_BINLOG' ] ( 'TABLE' | 'TABLES' )
                   [ <table-list> ]
                   [ 'WITH READ LOCK' | 'FOR EXPORT' ]
```

## Behavior, Privileges, and Limitations

- Both the bare and table-list forms invoke the global dirty-page/WAL flush. Names absent from the catalog are accepted, as in MySQL; a list does not restrict the physical flush to those tables.
- LOCAL and NO_WRITE_TO_BINLOG use the same maintenance or locking path. Plain FLUSH TABLES is already local and is not written to the binary log.
- Bare FLUSH TABLES WITH READ LOCK establishes a global read lock owned by the current session via the binlog management path; it is released with UNLOCK TABLES.
- A table list combined with WITH READ LOCK/FOR EXPORT returns error 1235 and does not acquire the requested lock.

## Privileges, Transaction, and Result Details

Requires global RELOAD. Both bare and table-list plain flushes implicitly commit first, including before an unsupported table-list locking option is reported. A nonexistent named table succeeds without a warning.

Bare FLUSH TABLES WITH READ LOCK, including LOCAL/NO_WRITE_TO_BINLOG, uses a separate global fence path and is supported. A named table list combined with WITH READ LOCK, or FOR EXPORT, returns 1235. UNLOCK TABLES releases the current connection's global fence. Plain table-list FLUSH performs a global dirty flush; it does not create an export-consistent table-file copy.

## Examples

```sql
FLUSH TABLES;
FLUSH TABLES orders, customer;
FLUSH TABLES WITH READ LOCK;
UNLOCK TABLES;
```

## See Also

- [Maintenance and administration index](README.md)
- [Syntax conventions](../syntax-conventions.md)
