# WAL recovery checks

Strict commits wait for WAL synchronization and the required directory
publication barriers. Group commit shares those barriers. Recovery uses the
released WAL, storage control, checkpoint and replication formats. It adds no
per-commit metadata file or extra synchronization barrier.

On startup, the server checks retained segment numbers after accounting for
checkpoint replacement, rejects empty segment files and requires increasing
record LSNs. Reserved LSNs can be unused. An initialized database needs
recoverable WAL and a valid start of history. Recovery accounts for native
base copies and checks the manifest range in restore workspaces. On ordinary
local recovery, a surviving commit ledger entry can reveal that the WAL ends
before a recorded commit. A replica can also detect local WAL behind its
durable progress.

These checks cannot prove that the final segment survived. If a complete
suffix disappears before data pages or other records reflect it, the remaining
bytes can match a legitimate crash. This is particularly relevant with
temporal tracking disabled. An incomplete active tail can be trimmed.
Keep verified backups and preserve the original directory on suspected
loss. [Forced recovery](configuration.md) can discard data and cannot
reconstruct missing WAL.

## Compatibility

Existing released directories need no WAL conversion. Review
[persisted expressions](changing-versions.md#persisted-expression-migration)
before switching builds. Directories written by the experimental build that
set a required witness feature are incompatible. The released reader rejects
unknown required features. Never clear control bits or delete evidence.
Use the matching experimental binary on an isolated copy for logical export,
or restore a verified backup taken before the experiment.
