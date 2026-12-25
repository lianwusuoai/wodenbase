# wodenbase Native Physical Replication

Maintain a wodenbase standby by streaming WAL from a primary. Choose
asynchronous or semi-synchronous replication, monitor progress and rehearse a
[planned switchover](#planned-switchover). Start with the
[local two-node example](#local-two-node-rehearsal) or the
[remote mutual TLS setup](#remote-mutual-tls-example).

Native replication runs independently of MySQL binlogs. For a MySQL source,
use the [logical receiver](mysql-migration.md). Native protocol v5 requires
matching physical formats and tracks four progress watermarks.

- `received_lsn`: network frames have passed envelope/WAL CRC and range validation;
- `durable_lsn`: frames have entered the replica's durable WAL;
- `applied_lsn`: frames have been projected into the online Database;
- `durable_applied_lsn`: satisfies both durable and applied — the only watermark allowed for semi-sync ACKs, restartpoints, and planned promotion.

Native replication peers must use compatible physical formats. Check the
[format registry](storage-format-versions.md) before connecting nodes.

Use `WB_DURABILITY=strict` on both nodes. A strict source streams WAL only
through its `Durable_LSN`. In relaxed mode it can send later records and
accept replica acknowledgments for them. If the source loses that tail on
restart, the two nodes can have different histories.

The local WAL tail cannot be inferred as applied within the process. After an apply failure, reconnection requests data from the last `durable_applied_lsn + 1`; a Database still alive within the same process skips the prefix it has already applied successfully, preventing a repeated BEGIN from temporarily overriding the visibility of already-committed transactions. Reconnect reconciles the progress watermark with the minimum of the engine's successfully applied position and the locally durable WAL position; received but failed records are retried. Restartpoints also preserve the WAL needed by the persisted progress file. After a process restart, recovery redoes the local WAL before advancing progress.

Prepared XA branches remain recoverable after promotion. Branches imported from
the former source can be resolved with local binlog disabled; their retained
intent files remain subject to recovery validation. The promotion boundary
separates imported branches from new local logging obligations. The base seed
and subsequent WAL also retain `sys.sys_config` settings.
After a replica restart, a streamed XA decision releases the recovered branch's
reservation, row/table locks, and prepared metadata locks. Rollback retains
these protections until its EndTxn compensation boundary, so subsequent DDL
can proceed without restarting or reseeding the replica.

When a replica applies a table definition, it also updates the minimum schema
version accepted for writes to the table and its partitions. After promotion,
a write using an older definition fails with error 1412 (table definition
changed), even if the ALTER changed only metadata or constraints. Retry the
transaction using the current definition.

## Local two-node rehearsal

Use a disposable directory tree and two terminals. The SQL ports are 14837/14838;
reserve native listener ports 13316/13317 for the current and future master.
Each node on the same host needs a distinct native listener port, including a replica that may later be promoted. Keep each node's WB_REPL_PORT stable across restarts; listener settings come from process configuration, not the persisted master endpoint. A promotion bind failure leaves the replica role unchanged and does not release an explicitly frozen old master. After confirming that the old master remains authoritative, use RESUME MASTER WRITES there to restore service.

Choose unused ports. Build `cargo build --locked --bin wodenbase`, then set the same
protected environment in both terminals (do not use a real production token):

```bash
mkdir -p /tmp/mydb/native-rehearsal
export WB_REPL_AUTH_TOKEN='local-rehearsal-token-replace-me'
export WB_MEMORY_TARGET=512M
```

Terminal A, fresh source:

```bash
WB_ROLE=master WB_REPL_BIND_HOST=127.0.0.1 WB_REPL_PORT=13316 \
  ./target/debug/wodenbase --data-dir /tmp/mydb/native-rehearsal/a --port 14837
```

Connect locally as root and create seed data on A before starting B:

```sql
CREATE TABLE test.repl_check(id INT PRIMARY KEY, value INT);
INSERT INTO test.repl_check VALUES(1,10);
SHOW WB MASTER STATUS;
```

Terminal B, fresh replica:

```bash
WB_ROLE=replica WB_REPL_MASTER_HOST=127.0.0.1 WB_REPL_MASTER_PORT=13316 \
  WB_REPL_BIND_HOST=127.0.0.1 WB_REPL_PORT=13317 \
  ./target/debug/wodenbase --data-dir /tmp/mydb/native-rehearsal/b --port 14838
```

B opens its SQL listener only after its base seed is installed. Connect using
`mysql -h127.0.0.1 -P14838 -uroot -p test`. On A insert another row, then read
SHOW WB MASTER STATUS and record its Durable_LSN. Poll SHOW WB REPLICA STATUS
on B until Durable_Applied_LSN reaches that recorded position, checking errors
and resync state each time. Use a fresh read statement on B to verify both rows;
a fixed sleep is not a catch-up barrier. See [status fields](statement/replication/status-fields.md).

For a planned switch, stop application writes and follow [Planned Switchover](#planned-switchover):
A runs STOP MASTER WRITES WAIT 30; copy its actual Fence_LSN and Fence_Token into
B's PROMOTE command. After B is confirmed master, A runs
`DEMOTE TO REPLICA WITH MASTER='127.0.0.1:13317'`. Check A's applied watermark
against B and verify a write on B appears on A. Never resume writes on both.
Restart existing directories with WB_ROLE=auto and the node's original listener
port/token settings; an explicit stale startup role fails. On failure inspect
Role/Resync_Required/Last_Status, retain files and complete any pending transition
before changing endpoints or requesting a controlled resync.

## Remote mutual TLS example

Loopback plaintext above is a local rehearsal. For remote peers, configure on
both nodes a CA and a node certificate/key, readable only by the server account:

```ini
[wodenbase]
repl_tls_mode = verify_identity
repl_tls_ca = /etc/wodenbase/repl-ca.pem
repl_tls_cert = /etc/wodenbase/node-cert.pem
repl_tls_key = /etc/wodenbase/node-key.pem
repl_bind_host = 0.0.0.0
repl_port = 3316
```

Use the source DNS name as repl_master_host on the replica, with a matching SAN
in the source certificate (or set repl_tls_server_name deliberately). Each peer
needs its own valid certificate and the same environment-only auth token. Keep
SQL TLS configuration separate from native replication TLS. For a controlled
role reversal both nodes need reachable listeners and valid peer identities.

## Configuration

Both peers require the same `WB_REPL_AUTH_TOKEN` (16–4096 bytes), supplied through a protected environment. Use a randomly generated secret and rotate it on both peers together. Authentication is checked before creating a slot or serving any WAL/base backup, including loopback connections; mTLS remains mandatory for non-loopback transport. A missing or invalid token fails startup explicitly. The master requires at least `WB_ROLE=master`; a new replica is configured with `WB_ROLE=replica`, `WB_REPL_MASTER_HOST`, and `WB_REPL_MASTER_PORT`. Existing data directories should use `WB_ROLE=auto` instead, with roles changed only through administrative SQL; startup fails when the explicit environment role conflicts with the persisted role. `FORCE_RESYNC` uses the persisted role for its controlled restart, overriding a stale initial role in the original environment. Ordinary startup still rejects conflicting explicit roles.

The replication listener binds to `127.0.0.1:3316` by default. TLS configuration:

```text
WB_REPL_TLS_MODE=auto|disabled|verify_identity
WB_REPL_TLS_CA=/path/ca.pem
WB_REPL_TLS_CERT=/path/node.pem
WB_REPL_TLS_KEY=/path/node-key.pem
WB_REPL_TLS_SERVER_NAME=replica-source.example.com   # optional
```

`auto` allows plaintext only on pure loopback with no certificates configured; any non-loopback bind/source requires a fully configured CA, certificate, and key and performs mutual TLS with hostname/IP SAN verification. `disabled` cannot bypass the non-loopback safety gate either.

Capacity settings: `WB_REPL_MAX_CONNECTIONS=16`, `WB_REPL_MAX_BASE_BACKUPS=1`, `WB_REPL_APPLY_QUEUE_BYTES=16777216` (16 MiB), `WB_REPL_BASE_BACKUP_DISK_RESERVE_PCT=10`. These environment settings use decimal integers, not size suffixes. Chunk, in-flight, TLS, and base-backup buffers are accounted under `NativeReplicationTransient` and subject to unified memory admission; `WB_MEMORY_TARGET` is an advisory sizing target, not their hard cap. The effective minimum of `WB_REPL_SEMI_SYNC_TIMEOUT_MS` is 1 ms (a configured 0 is clamped to 1 ms).

Physical replicas reject local DDL, including `CREATE TEMPORARY TABLE`. Abandoned and invalidated slot metadata remains visible until explicitly removed with `DROP WB REPLICA`; it does not pin WAL after invalidation/abandonment.

Cascading physical replication is not supported: a replica does not open a native replication listener. Connect each replica directly to a master. The storage control UUID is shared by a physical seed because file ownership checks depend on it; the node UUID in replication role state remains unique to each node.

Optimizer statistics are authoritative dictionary state received from the source. Query planning and EXPLAIN use those statistics or conservative estimates without publishing local catalog updates. Explicit persistent ANALYZE and histogram writes are rejected before mutation on a physical replica.

## Base Backup

Capture pauses admission of new writers and lets existing write transactions finish for up to `WB_REPL_BASE_BACKUP_DRAIN_MS` (default 3000 ms). A timeout releases admission and reports active source writers; it does not leave the source frozen. The subsequent file-copy window still pauses physical mutations. During these windows, applications must retry explicit write-admission errors (1290). Resolve XA PREPARED branches with XA COMMIT or XA ROLLBACK before seeding; the native seed protocol currently rejects them explicitly.

`WB_REPL_BASE_BACKUP_DRAIN_MS` accepts 0 through 3,600,000 ms. Capture runs on a blocking worker and sends progress heartbeats every five seconds; the replica's 60-second read timeout measures silence between frames, rather than total capture time. Disconnecting a replica cancels draining and private file copying at their next cancellation check and releases capture admission.

Native protocol version 5 streams large file manifests as bounded continuation frames followed by a final start frame. Each frame retains the 64 MiB protocol ceiling; manifests normally use 4 MiB chunks and are subject to unified memory admission. There is no single-frame limit on the complete file list. All manifest frames must identify the same backup LSN.

A failed initial boot can leave empty directories, zero-length dictionary heaps, and WAL headers. These do not constitute a completed seed: once a source is configured, wodenbase seeds the node while preserving its UUID. Existing progress, dictionary heap data, WAL records, or user object files prevent implicit initial seeding.

The master records the base backup LSN before its checkpoint. While write admission is fenced, it logs the current committed snapshot frontier in the WAL tail. Replaying this record lets a new replica use online indexes covered by that snapshot even when the master receives no further writes.

A new replica, or a replica carrying the `resync_required` marker, performs a base backup before the Database opens. Capture first drains existing writers within the configured deadline. The master pauses logical replication commits through their deferred durability/sidecar completion, briefly fences storage write admission, runs a checkpoint, and captures private copies of the manifest files; once capture completes it resumes writes and then transfers the backup. Capture also fences background purge, undo compaction, and checkpoints. The source needs temporary disk space for the private copies; the write pause scales with local copying, not network transfer. The backup includes heap/LOB/sequence/auto-increment, the physical allocation baseline of segmented undo, the temporal ledger/history, the data dictionary, and paginated Zone Maps. User B-tree files, including FULLTEXT postings, and all HNSW/IVF persistent objects (`.hnsw`/`.hvec`), generation manifests, models, retirement roots, and failure/job state are retained. FULLTEXT continues through logical index replay. Paged vector objects retain source page identities; resident objects load their persisted structures and apply the index journal. A source commit decision preserves normal MVCC visibility while affected ANN searches wait for the vector completion record. Missing or corrupt objects return explicit errors; storage failures do not trigger heap reconstruction or an exact-query fallback. See [vector storage and recovery](vector-indexes.md#storage-and-recovery).

New global B-tree generations stream as bounded private WAL images followed by logical index batches. The replica assembles the file on a background worker and waits for its durable completion before taking the catalog publication lock. Restartpoints retain the first image record until the generation is bound or discarded. Base backup drains in-progress global index builds before taking its WAL boundary.

Zone Map v8 uses 16 KiB standard pages, and the current physical page version is 3 (compatibility identifier `zone=8/3`). The `.zm` baseline must be transferred with the backup; subsequent increments are maintained by replaying physical FPIs and standard-page PageDeltas (see the current [storage format versions](storage-format-versions.md)). A PageDelta uses the full baseline page as its LZ4 dictionary and must match the baseline LSN and whole-page checksum, as well as the decoded 16 KiB length, new LSN, and checksum; a missing or corrupted baseline raises an explicit error instead of being padded with zero pages. The first modification, or a modification that cannot be proven to retain the full baseline, still records an FPI; recovery repairs torn pages with FPIs first and then applies the deltas in order. The capturing side flushes dirty data pages clean once more inside the summary write gate and then makes private copies of every streamed mutable file, including `.zm`, heaps, undo, and catalog files. This avoids a post-checkpoint rebuild producing a mixed baseline where the new Ready root is already on disk while the leaves are still old, and prevents in-place updates during the transfer from changing the captured summary. The WAL start point of the base backup remains `backup_lsn + 1`, with the boundary taken before the initial checkpoint; the extra flush does not advance this start point.

A physical replica does not rebuild or allocate Zone Map pages locally; when a summary is missing, untrusted, or corrupted it conservatively scans the heap and waits for the source to replay valid pages. Both queries and cost sampling compare a zone's `rebuild_scn` against the safe-SCN lower bound of registered read views: a rebuild summary newer than that bound must not exclude the corresponding zone, so rows that an older RR snapshot on the replica still needs to read are not missed after a rebuild shrinks on the source. Final row visibility is still decided by MVCC.

When a source is configured but persisted progress is missing, startup requires a new base backup. The receiver cannot infer a safe replay boundary from local data. Crash recovery rebuilds affected physical indexes from the recovered heap when their interrupted page layout cannot safely accept logical index redo. Recovered in-flight source transactions remain invisible to readers; bulk-built index pages retain a conservative writer bound for snapshot visibility checks.

Every file must strictly match its manifest path, contiguous offsets, declared length, EOF, and SHA-256. The replica writes into a staging tree on the same filesystem and replaces the data through a persistent install journal after `fsync` completes; a network interruption, verification failure, or insufficient disk never installs an incomplete backup. Data and replication progress commit together: a crash before the install-complete marker is persisted rolls back to the old directory, while a crash afterwards keeps the new directory and continues cleaning up the old one. Role/TLS/node-local configuration is never overridden from the master.

Seeding stops immediately on a duplicate node UUID, authentication failure, or protocol/format rejection. Correct the node identity, token, or source configuration and restart.

When the master is temporarily unreachable, bootstrap retries up to the configured attempt limit with exponential backoff (the initial interval is set by `WB_REPL_RECONNECT_MS`, clamped to 100 ms–30 s, at most 30 s afterwards). It does not listen for SQL until seeding completes. The backup concurrency permit covers the entire transfer, and the backup freeze is independent of STOP/RESUME MASTER WRITES.

## Status and Administration

```sql
SHOW WB MASTER STATUS;
SHOW WB REPLICA STATUS;
SHOW WB REPLICAS;
```

`SHOW WB REPLICAS` separates connection state from WAL retention state: a disconnected slot may still retain WAL but immediately leaves the semi-sync quorum. `Replica_Acked_LSN` is the per-slot watermark maintained by the master; MASTER STATUS additionally lists the number of invalidated and abandoned slots. An invalidated slot regains WAL retention protection at an approved new backup or a valid resume boundary; an ordinary ACK does not unconditionally revive an invalidated slot. An ACK must satisfy `applied ≤ durable ≤ received ≤ highest_sent ≤ source durable/current`, and an ACK that runs ahead causes a disconnect.

### Pause, reset or change the source

| Goal | Command | Effect on the replica |
| --- | --- | --- |
| Pause replay | [STOP WB REPLICATION](statement/replication/stop-wb-replication.md) | Keeps the endpoint and progress. Use a plain START to resume. |
| Detach from the source | [RESET WB REPLICATION](statement/replication/reset-wb-replication.md) | Clears the endpoint, progress and resync marker. The replica stays read-only with the event scheduler disabled. |
| Configure a standalone node or a replica without an endpoint | [CHANGE WB MASTER TO](statement/replication/change-wb-master.md) | Enables replica write protection and marks the node for a new base backup. |
| Repoint a configured replica | `STOP WB REPLICATION`, then `CHANGE WB MASTER TO` | Preserves progress. Without a resync marker, START attempts to resume from the new source. |

**Before restarting a detached replica**, remove `WB_REPL_MASTER_HOST` and
any equivalent startup source setting. An existing seeded replica can open
for administration without a source. A fresh replica requires one. If a
source is available after RESET, startup can replace local data because
progress is missing. Disabling `WB_REPL_AUTO_START` only prevents automatic
receiver startup on the replica. It does not skip the base backup.

After START, inspect [SHOW WB REPLICA STATUS](statement/replication/status-fields.md#show-wb-replica-status).
A successful START can precede the source's checks for compatible history
and retained WAL. Check `Receiver_Running`, `Last_Status` and
`Resync_Required`, then verify replay against a known source position.
A resync marker with a configured source triggers a new seed on restart.

### Request a new base backup

[START WB REPLICATION FORCE_RESYNC](statement/replication/start-wb-replication.md)
requires `SYSTEM_VARIABLES_ADMIN`, `SHUTDOWN` and in-process RESTART support.
It checks source eligibility with a 10-second timeout. An unreachable source,
authentication failure or existing XA PREPARED branch fails the check before
the command writes a marker or disconnects clients. The probe neither freezes
writes nor creates a slot. Capture checks XA again.

After a successful probe the command requests a controlled restart, which
disconnects clients and replaces local data with a new backup. If
`WB_REPL_AUTO_START=OFF`, issue a plain START after seeding. On platforms
without RESTART support, use a manual restart with a configured source and
a pending resync marker.

### Old Read Snapshots and Physical Reclamation

An old RR transaction or a statement still executing on the replica may need rows the master has already deleted. When the master sends the physical slot reclamation `SlotReclaim`, the replica keeps the page and the undo access entry and defers replay of that record if the delete is still invisible to the replica's oldest registered snapshot. `Last_Status` in `SHOW WB REPLICA STATUS` reports `physical replication replay blocked by active snapshot` together with the snapshot SCN, the reclamation LSN, and the page-slot location.

The failed record does not advance `Applied_LSN` or `Durable_Applied_LSN`; the received and durable-WAL watermarks may run ahead. The receiver retries automatically with the existing reconnection backoff and catches up once the old transactions finish and the statements release their read views; no manual replication restart is needed. Replication lag may grow in the meantime, so long-running transactions should COMMIT or ROLLBACK promptly.

This mechanism does not report replica snapshots back to the master and does not change the master's undo/WAL retention policy; do not assume from it that history is retained indefinitely. Reclaimed WAL, invalidated slots, and divergent histories are still handled by the existing resume/re-seed rules.

## Planned Switchover

Designate one coordinator and one promotion candidate. Keep all other
candidates isolated from application writes. Each replica checks its own
cached fence information. Multiple replicas can see the same valid token,
and a replica can briefly accept an old token after the source resumes writes.
Discard tokens from abandoned switches.

After a new seed, verify incremental replay before promoting a replica,
including with `FORCE FENCED`. The seed itself initializes
`Durable_Applied_LSN` to the backup position. Record a later durable source
LSN and check that `Durable_Applied_LSN` reaches it and `Local_Next_LSN`
passes it. The local allocation position alone cannot prove replay.

1. Finish seeding and sequence policy changes before obtaining the final
   fence. On the old master run `STOP MASTER WRITES WAIT 30`. Require a
   successful result with `Fence_LSN`, `Timeline_ID` and `Fence_Token`.
   A timeout can leave a provisional fence. Keep application writes blocked
   externally. Verify that `Current_LSN` and `Durable_LSN` in
   `SHOW WB MASTER STATUS` still match the fence before promotion.
   A new base backup, a sequence policy change or recovery can advance WAL.
   If the position has changed, stop the switch and obtain a fresh fence
   while the old master is still the only writer.
2. On the designated replica, run the following command with the returned LSN and token.

   ```sql
   PROMOTE TO MASTER AT LSN <Fence_LSN>
     FENCE_TOKEN='<Fence_Token>' WAIT 30;
   ```

   The replica checks the cached source freeze flag, fence LSN, token hash,
   freshness of the progress update and durable-applied position. Active read
   snapshots block the switch. The replica stops the receiver, applies the
   remaining local WAL, rolls back unfinished source transactions, restores
   prepared XA branches and checkpoints before opening the new timeline.
   If promotion fails, check the role and receiver state. Even an incorrect
   sequence epoch can leave the receiver stopped.

   If sequence synchronization uses `remote_apply`, append the confirmed current
   `SEQUENCE_SYNC_EPOCH=<epoch>` after WAIT. Omitting it or supplying another
   epoch blocks promotion. Record the persisted epoch during preparation. See
   [sequence synchronization administration](statement/replication/change-wb-sequence-sync.md).
3. Confirm the new master before running
   `DEMOTE TO REPLICA WITH MASTER='new-primary:3316'` on the old one.
   DEMOTE rejects a durable LSN past the old master's fence. To resume
   directly, the old timeline must be the parent of the new timeline,
   the old master's position must be at or before the fork, and the
   new master must still have the required WAL. Verify receiver status
   and catch-up. If demotion fails, isolate the old node and preserve
   its files for reconciliation.

If the frozen old master restarts during this procedure, recovery can append
internal WAL beyond the recorded fence. Do not assume the old `Fence_LSN` and
token remain valid. Before promotion, while the old node is still the sole
writer authority, abort the switch with `RESUME MASTER WRITES`, freeze it again
and obtain a fresh fence/token before retrying promotion. Once the new master
has been promoted, keep the old node externally isolated; do not use RESUME
to bypass a DEMOTE fence error. Rejoining may require an explicit full reseed
from the authoritative new master. This conservative rejection prevents
joining divergent histories.

For unplanned replica promotion, externally isolate the old master before
issuing `PROMOTE TO MASTER FORCE FENCED`. Append `SEQUENCE_SYNC_EPOCH=<epoch>`
when strict sequence synchronization requires it. The replica starts from
its durable-applied position and attempts to apply the remaining local WAL
before choosing the fork. Unreplicated changes can be lost. wodenbase has
no automatic master election or consensus.

Before promotion, complete replicated undo frames beyond missing source physical allocation prefixes are persisted at local offsets with durable source-ID aliases. Unlogged allocations lost in a source crash therefore cannot permanently block failover. Transaction undo chains are preserved, and missing logical before-images still fail rollback and prevent promotion.

Promotion reserves the replication listener before changing the durable role. A listener bind failure leaves the node in its previous role.

After native promotion, reconfigure MySQL binlog downstream consumers from a
verified baseline on the new primary. Native role changes use WAL timelines;
existing downstream GTID and file-position coordinates require separate
reconciliation.

### Connection Recovery and Wait Cancellation

Connection failures without progress (including an already-connected identical node UUID) back off exponentially from the configured initial reconnect interval, with a base delay capped at 60 seconds and ±20% jitter; the backoff resets once the persisted apply position advances. An identical UUID does not preempt an existing connection, preventing mistakenly started clones from kicking each other offline; stop the surplus instance or reinitialize the clone's replication identity. The sender checks for missing inbound frames on heartbeat ticks and closes the connection after `max(6 × heartbeat, 30s)` of silence. A blocked stream write can delay the check.

If opening the master-side WAL hits a transient IO error, the connection is dropped and reconnection is allowed without generating a permanent resync marker; a reclaimed position or divergent history still requires a rebuild. Frame reading preserves progress across heartbeats and new-WAL notifications, so brief fragmentation does not break protocol parsing.

`PROMOTE … WAIT` and `STOP MASTER WRITES … WAIT` support cancellation via `KILL QUERY`. Canceling STOP MASTER WRITES does not automatically unfreeze the master, preserving the already-persisted fencing state. `RESET WB REPLICATION` preserves a physical replica's read-only role and keeps background event execution disabled.

## Logical downstreams and read catch-up

A physical replica cannot serve a MySQL binlog downstream. Physical WAL replay
does not regenerate logical binlog events, including when `log_replica_updates`
is enabled. `COM_BINLOG_DUMP` and `COM_BINLOG_DUMP_GTID` return error 1235 on such
a node instead of streaming an incomplete history. Use a source that generates
logical binlog events; native physical replication remains the supported path
for replicating the received physical history.

Physical replication defaults to asynchronous mode. With
`WB_REPL_MODE=semi_sync`, a commit can still succeed without enough replica
acknowledgments if too few replicas are available or the wait times out.
Check `Semi_Sync_Degraded_Commits` and `Semi_Sync_Timeout_Commits` in
`SHOW WB MASTER STATUS`.

Heartbeat and chunk publication intervals can delay replay and status updates
after a source commit. A fixed delay cannot guarantee that a replica is current.
Record the desired source LSN and wait for the replica's
`Durable_Applied_LSN` to reach it before starting a fresh read statement
or transaction. Existing repeatable-read snapshots retain their original
view. Planned promotion already enforces the explicit fence-LSN barrier.

## Sequence reservations

Sequence definitions, catalog recovery states and compact nontransactional reservations all travel in
the native WAL stream. Replicas apply the runtime state online, pin unmaterialized reservations at
restartpoints and reconstruct safe counters before promotion opens writes. Nodes must match the
current catalog and WAL versions in the [storage format registry](storage-format-versions.md).
No `.seq` files are involved.

`remote_apply` sequences require every explicitly configured remote candidate to acknowledge a
durable-applied reservation before its window becomes usable. Timeout never degrades this policy.
Strict promotion additionally requires the operator's current `SEQUENCE_SYNC_EPOCH=<n>`; candidate
changes require STOP MASTER WRITES, a new persisted configuration epoch and full catch-up. This
policy is independent of best-effort semi-sync. See [Sequences](sequences.md) for operational SQL,
replacement replicas and guarantee conditions.

### Bootstrap and failure limits

Physical replicas report `read_only=ON` and `super_read_only=ON`, reflecting the
effective write policy. These variables cannot disable physical-replica write
protection; promotion changes the role and removes that role-imposed policy.

`WB_REPL_BOOTSTRAP_MAX_ATTEMPTS` defaults to 10 failed seed attempts. Exhaustion exits with the last error and preserves files for repair and restart; set it to 0 for indefinite retries of transient failures. Each backup frame read and write (including flush) has a 60-second timeout. Transfer chunks honor the smaller of the configured source chunk size and the replica's advertised limit. The receive staging directory is inside the data directory, on the same filesystem as installed objects; failed attempts remove partial staging before checking available space or reconnecting. A live seed slot retains WAL through transfers longer than `WB_REPL_SLOT_TIMEOUT_MS`, subject to the configured WAL byte cap. The seed lease ends at the first streaming ACK, rather than when bytes enter TCP buffers; after disconnect it allows at least 60 seconds for installation/recovery before the slot can expire. Snapshot file descriptors are opened one at a time during transfer; abandoned private snapshots are removed on startup under the data-directory lock.

The handshake advertises the source heartbeat interval. The replica's idle watchdog uses six times the larger peer interval (at least five seconds). Configuration/format handshake rejections stop the receiver with a visible status instead of retrying indefinitely. Five repeated online apply failures without progress also stop the receiver; repair the cause and run `START WB REPLICATION`. Transient overlap-read I/O errors do not mark healthy WAL as a poison frame.

Administrative role transitions reject concurrent transitions explicitly. An unfinished promotion must be completed before RESET or CHANGE MASTER, and promotion cannot proceed while a receiver/applier is still stopping. Semi-sync waits occur after transaction lock release; query cancellation ends the best-effort wait without changing an already committed transaction's outcome.
