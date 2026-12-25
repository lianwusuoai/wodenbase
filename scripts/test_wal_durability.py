#!/usr/bin/env python3
"""Verify recovery rejects damage identifiable in the released WAL format.

Only owned loopback servers and private crash snapshots below /tmp/mydb are used.
This is a process-crash and file-loss test, not a power-failure simulation.
"""
import argparse
import hashlib
import json
from pathlib import Path
import shutil

from test_native_readiness import Servers, free_port, query


def wal_files(root):
    return sorted(p for p in (root / 'system/wal').glob('wal-*.log*')
                  if p.name.endswith(('.log', '.log.pending')))


def check_format(root):
    assert not (root / 'system/wal-durability.v1').exists()
    control = (root / 'system/storage.control').read_bytes()
    assert len(control) == 128 and control[24:40] == bytes(16)


def evidence(root):
    files = wal_files(root) + [root / 'system/wal-durability.v1', root / 'system/storage.control']
    return {str(p.relative_to(root)): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in files if p.exists()}


def clone(source, destination):
    shutil.copytree(source, destination,
                    ignore=shutil.ignore_patterns('disk-recovery.reserve', 'wodenbase.lock'))


def run(binary, root, observe=False):
    servers = Servers(binary, root)
    results = []
    env = dict(WB_CHECKPOINT_INTERVAL_MS='0', WB_CHECKPOINT_WAL_BYTES='0',
               WB_WAL_SEGMENT_BYTES='65536', WB_WAL_SEGMENT_PREP='0',
               WB_DISK_RECOVERY_RESERVE_BYTES='16777216')
    try:
        for retention in ['0', '300000']:
            options = dict(env, WB_UNDO_RETENTION_MS=retention)
            source_name = 'source-' + retention
            process, connection = servers.start(source_name, free_port(), options)
            query(connection, 'CREATE TABLE t(id INT PRIMARY KEY,v VARCHAR(512),KEY by_v(v(12)))')
            query(connection, 'ALTER SYSTEM CHECKPOINT')
            query(connection, 'BEGIN')
            for first in range(0, 8000, 200):
                query(connection, 'INSERT INTO t VALUES ' + ','.join(
                    f"({i},'{i:0400d}')" for i in range(first, first + 200)))
            query(connection, 'COMMIT')
            assert query(connection, 'SELECT COUNT(*) FROM t') == ((8000,),)
            process.kill()
            process.wait(timeout=15)
            connection.close()
            source = root / source_name
            effective = [p for p in wal_files(source)
                         if any(p.read_bytes()[64:112])]
            assert len(effective) >= 4
            if not observe:
                check_format(source)
            cases = ['control', 'all', 'head', 'middle', 'zero']
            # A missing suffix can be indistinguishable from an interrupted
            # transaction without a surviving commit ledger. Probe that case
            # only in observation mode, never count it as a passing gate.
            if retention != '0' or observe:
                cases += ['tail', 'short-tail']
            for case in cases:
                name = retention + '-' + case
                destination = root / name
                clone(source, destination)
                copied = [destination / p.relative_to(source) for p in effective]
                if case in ('tail', 'short-tail'):
                    # Drop unused trailing segments too. Otherwise deleting
                    # the final data segment would merely test a middle gap.
                    for spare in wal_files(destination):
                        if spare.name > copied[-1].name:
                            spare.unlink()
                if case == 'all':
                    for p in wal_files(destination):
                        p.unlink()
                elif case == 'head':
                    copied[0].unlink()
                elif case == 'tail':
                    copied[-1].unlink()
                elif case == 'middle':
                    copied[len(copied) // 2].unlink()
                elif case == 'zero':
                    copied[-1].write_bytes(b'')
                elif case == 'short-tail':
                    p = copied[-1]
                    data = p.read_bytes()
                    p.write_bytes(data[:max(64, len(data) // 2)])
                before = evidence(destination)
                row = dict(retention_ms=retention, case=case)
                try:
                    p, c = servers.start(name, free_port(), options)
                except AssertionError as error:
                    row.update(started=False, error=str(error))
                    assert case != 'control', row
                    if not observe:
                        assert evidence(destination) == before, ('rejection changed evidence', row)
                        diagnostic = (root / (name + '.log')).read_text()
                        assert 'WAL' in diagnostic, diagnostic[-1000:]
                        if case in ('tail', 'short-tail'):
                            assert 'commit ledger is ahead' in diagnostic, diagnostic[-1000:]
                    # Salvage cannot repair a missing segment or ledger mismatch.
                    try:
                        forced_process, forced_connection = servers.start(name, free_port(), dict(options, WB_WAL_FORCE_RECOVER='1'))
                    except AssertionError:
                        if not observe:
                            assert evidence(destination) == before
                    else:
                        row['force_accepted'] = True
                        forced_process.terminate()
                        forced_process.wait(timeout=30)
                        forced_connection.close()
                        if not observe:
                            raise AssertionError(('force bypassed durability evidence', row))
                else:
                    row.update(started=True, count=query(c, 'SELECT COUNT(*) FROM t')[0][0])
                    if not observe:
                        assert case == 'control', ('damaged acknowledged WAL was accepted', row)
                    if case == 'control':
                        assert row['count'] == 8000
                        query(c, "INSERT INTO t VALUES(8001,'after recovery')")
                        query(c, 'BEGIN')
                        query(c, "INSERT INTO t VALUES(8002,'rollback')")
                        query(c, 'ROLLBACK')
                        assert query(c, 'SELECT COUNT(*) FROM t') == ((8001,),)
                    p.terminate()
                    p.wait(timeout=30)
                    c.close()
                results.append(row)
                (root / 'results.json').write_text(json.dumps(results, indent=2) + '\n')
                print(json.dumps(row), flush=True)
    finally:
        servers.close()
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--observe', action='store_true', help='record baseline behavior without accepting it as a passing gate')
    args = parser.parse_args()
    root = args.output.resolve()
    if not root.is_relative_to(Path('/tmp/mydb').resolve()):
        parser.error('output must be below /tmp/mydb')
    root.mkdir(parents=True, exist_ok=False)
    run(args.binary.resolve(), root, args.observe)


if __name__ == '__main__':
    main()
