#!/usr/bin/env python3
"""Compare server binaries on private strict-durability SQL workloads.

Build all variants with the same release configuration before running this.
Example: --variant baseline=/path/old --variant protected=/path/new
All artifacts and data must be in a new directory below /tmp/mydb.
"""
import argparse
import concurrent.futures
import hashlib
import json
import multiprocessing
from pathlib import Path
import platform
import pymysql
import statistics
import time

from test_native_readiness import Servers, free_port, query


def metrics(connection):
    return dict(query(connection, 'SELECT * FROM information_schema.wb_engine_status'))


def measured_delta(before, after):
    keys = ('wal_syncs', 'wal_sync_total_us', 'wal_logical_records',
            'wal_rotation_count', 'wal_rotation_critical_total_us',
            'group_commit_batches', 'group_commit_waiters',
            'group_commit_leader_wait_total_us', 'group_commit_follower_wait_total_us',
            'group_commit_sync_op_total_us', 'group_commit_high_water_released')
    return {key: int(after[key]) - int(before[key]) for key in keys
            if key in after and key in before}


def writer(index, port, transactions, warmup, workload, ready, start, done):
    connection = pymysql.connect(host='127.0.0.1', port=port, user='root',
                                 password='root', database='test', autocommit=True,
                                 binary_prefix=True, read_timeout=30, write_timeout=30)
    try:
        def execute(n):
            key = index * 128 + n % 64
            if workload == 'transfer':
                query(connection, 'BEGIN')
            query(connection, f'UPDATE counters SET v=v+1 WHERE id={key}')
            if workload == 'transfer':
                query(connection, f'UPDATE counters SET v=v-1 WHERE id={key+64}')
                query(connection, 'ROLLBACK' if n % 8 == 0 else 'COMMIT')
        for n in range(warmup):
            execute(n)
        ready.wait(timeout=90)
        start.wait(timeout=90)
        samples = []
        for n in range(transactions):
            began = time.perf_counter_ns()
            execute(n)
            samples.append((time.perf_counter_ns() - began) / 1e6)
        done.wait(timeout=90)
        return samples
    finally:
        connection.close()


def run(binary, root, name, clients, transactions, warmup, workload, method):
    servers = Servers(binary, root)
    options = dict(WB_CHECKPOINT_INTERVAL_MS='0', WB_CHECKPOINT_WAL_BYTES='0',
                   WB_UNDO_RETENTION_MS='0', WB_DISK_RECOVERY_RESERVE_BYTES='16777216')
    if method != 'default':
        options['WB_WAL_SYNC_METHOD'] = method
    try:
        process, connection = servers.start(name, free_port(), options)
        query(connection, 'CREATE TABLE counters(id INT PRIMARY KEY,v BIGINT NOT NULL)')
        query(connection, 'INSERT INTO counters VALUES ' + ','.join(
            f'({i},0)' for i in range(clients * 128)))
        query(connection, 'ALTER SYSTEM CHECKPOINT')
        # Separate clients avoid imposing one Python interpreter's GIL on all
        # connections. Startup, warmup and result IPC are outside the timer.
        context = multiprocessing.get_context('spawn')
        with context.Manager() as manager:
            ready, start, done = [manager.Barrier(clients + 1) for _ in range(3)]
            with concurrent.futures.ProcessPoolExecutor(max_workers=clients,
                                                       mp_context=context) as pool:
                futures = [pool.submit(writer, index, connection.port, transactions,
                                       warmup, workload, ready, start, done)
                           for index in range(clients)]
                ready.wait(timeout=90)
                query(connection, 'UPDATE counters SET v=0')
                before = metrics(connection)
                began = time.perf_counter_ns()
                start.wait(timeout=90)
                done.wait(timeout=90)
                elapsed = (time.perf_counter_ns() - began) / 1e9
                samples = [sample for future in futures for sample in future.result()]
        after = metrics(connection)
        expected = clients * transactions if workload == 'update' else 0
        assert query(connection, 'SELECT SUM(v) FROM counters')[0][0] == expected
        if workload == 'transfer':
            committed = transactions - (transactions + 7) // 8
            assert query(connection, 'SELECT SUM(ABS(v)) FROM counters')[0][0] == 2 * clients * committed
        samples.sort()
        result = dict(clients=clients, transactions=clients * transactions,
                      workload=workload, sync_method=before['wal_sync_method'],
                      seconds=elapsed, tps=clients * transactions / elapsed,
                      p50_ms=statistics.median(samples),
                      p95_ms=samples[int(len(samples) * .95)],
                      p99_ms=samples[int(len(samples) * .99)],
                      counters=measured_delta(before, after))
        # Verify every observed commit and rollback remains visible after SIGKILL.
        model = query(connection, 'SELECT id,v FROM counters ORDER BY id')
        port = connection.port
        process.kill()
        process.wait(timeout=15)
        connection.close()
        _, recovered = servers.start(name, port, options)
        assert query(recovered, 'SELECT id,v FROM counters ORDER BY id') == model
        result['crash_readback_passed'] = True
        return result
    finally:
        servers.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--variant', action='append', required=True, metavar='NAME=PATH')
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--clients', type=int, nargs='+', default=[1, 4, 16])
    parser.add_argument('--transactions', type=int, default=20000)
    parser.add_argument('--warmup', type=int, default=1000)
    parser.add_argument('--rounds', type=int, default=3)
    parser.add_argument('--workload', choices=['update', 'transfer'], default='update')
    parser.add_argument('--sync-method', choices=['default', 'fullfsync'], default='default')
    args = parser.parse_args()
    variants = {}
    for item in args.variant:
        name, path = item.split('=', 1)
        if not name or any(c not in 'abcdefghijklmnopqrstuvwxyz0123456789_-' for c in name):
            parser.error('variant names must contain lowercase ASCII letters, digits, _ or -')
        if name in variants:
            parser.error('duplicate variant name')
        variants[name] = Path(path).resolve(strict=True)
    if min(args.clients + [args.transactions, args.rounds]) <= 0 or args.warmup < 0:
        parser.error('counts must be positive; warmup may be zero')
    root = args.output.resolve()
    if not root.is_relative_to(Path('/tmp/mydb').resolve()):
        parser.error('--output must be below /tmp/mydb')
    root.mkdir(parents=True, exist_ok=False)
    result = dict(environment=dict(platform=platform.platform(), machine=platform.machine(),
                  driver='one spawned Python process per client; synchronized timed window',
                  harness_sha256=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
                  build='Caller-supplied binaries; use matching locked release builds',
                  binary_sha256={name: hashlib.sha256(path.read_bytes()).hexdigest()
                                 for name, path in variants.items()}),
                  arguments=vars(args).copy(), runs=[])
    result['arguments']['output'] = str(root)
    labels = list(variants)
    for clients in args.clients:
        for repeat in range(args.rounds):
            order = labels[repeat % len(labels):] + labels[:repeat % len(labels)]
            for label in order:
                name = f'{label}-{clients}-{repeat}'
                row = run(variants[label], root, name, clients, args.transactions,
                          args.warmup, args.workload, args.sync_method)
                row.update(variant=label, repeat=repeat)
                result['runs'].append(row)
                (root / 'results.json').write_text(json.dumps(result, indent=2) + '\n')
                print(json.dumps(row), flush=True)


if __name__ == '__main__':
    main()
