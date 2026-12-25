# `CREATE EVENT`

## Description

Creates a one-time or recurring scheduled event with its SQL routine body.

## Syntax

```ebnf
<create-event> ::= 'CREATE' [ 'DEFINER' [ '=' ] <account> ]
                   'EVENT' [ 'IF NOT EXISTS' ] <qualified-name>
                   'ON SCHEDULE' <event-schedule>
                   [ 'ON COMPLETION' [ 'NOT' ] 'PRESERVE' ]
                   [ 'ENABLE' | 'DISABLE' | 'DISABLE ON SLAVE' ]
                   [ 'COMMENT' <string-literal> ]
                   'DO' <routine-statement>
<event-schedule> ::= 'AT' <expr>
                     | 'EVERY' <interval-value> <interval-unit>
                       [ 'STARTS' <expr> ] [ 'ENDS' <expr> ]
```

## Behavior and Limitations

- Each body statement starts a fresh NOW()/UTC_TIMESTAMP() clock, shared by
  its stored functions and triggers.
- Workers recheck the definition, scheduler state and recurring end time before starting a queued body. DROP, DISABLE and scheduler OFF do not undo work that already started. A re-enabled scheduler can still run an eligible pending occurrence.
- AT/STARTS/ENDS are evaluated as runtime constants; time zones follow session/event-definition semantics. Numeric time expressions return an explicit error — convert Unix seconds with `FROM_UNIXTIME()`; compact numeric date literals are not supported.
- The EVERY interval must be positive, with no single component exceeding 2147483647; compound units such as `YEAR_MONTH` and `DAY_SECOND` are supported.
- The routine body supports a single SQL statement as well as `BEGIN … END`, reusing stored program local variables, branches, loops, and exception handling.
- The event scheduler executes the routine body according to its state; execution privileges are checked as the definer.
- LAST_EXECUTED records the claimed scheduled occurrence durably before its body starts. If that write fails, the body does not run. A crash does not retry that occurrence; it may leave partial body effects or skip a claimed body. Use application transactions and idempotent operations when required. This is not an exactly-once body guarantee.
- ON COMPLETION controls whether the definition is kept after a one-time event finishes; with PRESERVE the definition is kept after completion and marked DISABLED.
- A past AT or an expired recurring ENDS never executes the body during CREATE. NOT PRESERVE returns note 1588 without retaining the event. PRESERVE retains a disabled definition with note 1544. ENDS must be later than STARTS (1543). CURRENT_TIMESTAMP is evaluated at the schedule's time precision.

## Context, Errors, and Lifecycle

Requires EVENT on the schema and uses an implicit-commit boundary. A specified definer is validated separately; execution uses its privileges and the SQL mode/character-set/time-zone settings captured by the definition. Global event_scheduler must permit execution; ENABLE alone does not override an OFF/DISABLED scheduler.

The default ON COMPLETION NOT PRESERVE drops an expired/completed one-time definition; PRESERVE retains it disabled. AT/STARTS/ENDS accept supported timestamp expressions rather than unconverted Unix numbers. Compound intervals must be positive and within the documented component limit. SHOW EVENTS/SHOW CREATE EVENT inspect persisted schedule/state, not confirmation that every body execution succeeded. Event work cannot be made rollbackable by rolling back the connection that created the event.

## Examples

```sql
CREATE EVENT purge_sessions
ON SCHEDULE EVERY 1 HOUR
DO DELETE FROM session_token WHERE expires_at < NOW();
```

## See Also

- [Stored programs index](README.md)
- [Syntax conventions](../syntax-conventions.md)
