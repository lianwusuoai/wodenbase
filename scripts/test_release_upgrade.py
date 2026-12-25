#!/usr/bin/env python3
"""Verify legacy expression-index upgrade refusal and the documented migration.

Both binaries run only on private loopback instances; --output must be new.
"""
import argparse
import json
from pathlib import Path

from test_native_readiness import Servers, free_port, query
from test_wal_durability import clone, check_format


def run(old_binary, binary, root):
    old = Servers(old_binary, root)
    current = Servers(binary, root)
    options = dict(WB_CHECKPOINT_INTERVAL_MS='0', WB_CHECKPOINT_WAL_BYTES='0',
                   WB_DISK_RECOVERY_RESERVE_BYTES='16777216')
    results = {}
    try:
        process, c = old.start('original', free_port(), options)
        for sql in ['CREATE TABLE t(id INT PRIMARY KEY,f FLOAT,d DATETIME(6))',
                    "INSERT INTO t VALUES(1,0.1,'2024-06-30 00:00:00.500000'),(2,0.2,'2024-06-30 00:00:00.123456')",
                    'CREATE INDEX by_f ON t((CAST(f AS DECIMAL(20,10))))',
                    'CREATE INDEX by_d ON t((CAST(d AS DECIMAL(30,6))))']:
            query(c, sql)
        assert query(c, 'SELECT id FROM t FORCE INDEX(by_f) WHERE CAST(f AS DECIMAL(20,10))=0.1') == ((1,),)
        process.terminate()
        process.wait(timeout=15)
        c.close()
        clone(root / 'original', root / 'refused')
        clone(root / 'original', root / 'migration')
        for attempt in range(2):
            try:
                current.start('refused', free_port(), options)
            except AssertionError:
                assert 'expression migration' in (root / 'refused.log').read_text()
            else:
                raise AssertionError('unsafe legacy expression index was admitted')
            check_format(root / 'refused')
        results['unsafe_index_upgrade_refused_twice'] = True
        # Prepare a separate pristine pre-upgrade copy with the original build.
        process, c = old.start('migration', free_port(), options)
        query(c, 'DROP INDEX by_f ON t')
        query(c, 'DROP INDEX by_d ON t')
        process.terminate()
        process.wait(timeout=15)
        c.close()
        process, c = current.start('migration', free_port(), options)
        check_format(root / 'migration')
        query(c, 'CREATE INDEX by_f ON t((CAST(f AS DECIMAL(20,10))))')
        query(c, 'CREATE INDEX by_d ON t((CAST(d AS DECIMAL(30,6))))')
        predicates = [('by_f', 'CAST(f AS DECIMAL(20,10))=0.1000000015'),
                      ('by_d', 'CAST(d AS DECIMAL(30,6))=20240630000000.500000')]
        for index, predicate in predicates:
            assert query(c, f'SELECT id FROM t FORCE INDEX({index}) WHERE {predicate}') == ((1,),)
            assert query(c, f'SELECT id FROM t IGNORE INDEX({index}) WHERE {predicate}') == ((1,),)
        checks = query(c, 'CHECK TABLE t EXTENDED')
        assert all(row[-1] == 'OK' for row in checks), checks
        process.kill()
        process.wait(timeout=15)
        c.close()
        process, c = current.start('migration', free_port(), options)
        for index, predicate in predicates:
            assert query(c, f'SELECT id FROM t FORCE INDEX({index}) WHERE {predicate}') == ((1,),)
        results['drop_upgrade_recreate_restart'] = True
        results['check_table_extended'] = checks
        process.terminate()
        process.wait(timeout=15)
        c.close()
        # Never run the old expression kernel on rebuilt keys. Use an
        # ordinary schema for a physical round trip across both binaries.
        process, c = old.start('roundtrip', free_port(), options)
        query(c, 'CREATE TABLE t(id INT PRIMARY KEY,v INT, KEY by_v(v))')
        query(c, 'INSERT INTO t VALUES(1,1)')
        process.terminate()
        process.wait(timeout=15)
        c.close()
        control = root / 'roundtrip/system/storage.control'
        original = control.read_bytes()
        process, c = current.start('roundtrip', free_port(), options)
        query(c, 'INSERT INTO t VALUES(2,2)')
        query(c, 'BEGIN')
        query(c, 'UPDATE t SET v=v+10')
        query(c, 'ROLLBACK')
        process.kill()
        process.wait(timeout=15)
        c.close()
        check_format(root / 'roundtrip')
        assert control.read_bytes() == original
        process, c = old.start('roundtrip', free_port(), options)
        assert query(c, 'SELECT id,v FROM t ORDER BY id') == ((1,1),(2,2))
        assert query(c, 'SELECT id FROM t FORCE INDEX(by_v) WHERE v=2') == ((2,),)
        assert all(row[-1] == 'OK' for row in query(c, 'CHECK TABLE t EXTENDED'))
        process.terminate()
        process.wait(timeout=15)
        c.close()
        results['unchanged_control_and_legacy_crash_reopen'] = True
        # The released catalog has no migration marker. Check a stale
        # generated value and a constraint that changes truth value too.
        for name, definition in [
                ('generated', 'g DECIMAL(20,10) GENERATED ALWAYS AS(CAST(f AS DECIMAL(20,10))) STORED'),
                ('constraint', 'CHECK(CAST(f AS DECIMAL(20,10))=0.1)')]:
            process, c = old.start(name, free_port(), options)
            query(c, f'CREATE TABLE t(f FLOAT,{definition})')
            query(c, 'INSERT INTO t(f) VALUES(0.1)')
            process.terminate()
            process.wait(timeout=15)
            c.close()
            try:
                current.start(name, free_port(), options)
            except AssertionError:
                assert 'expression migration' in (root / (name + '.log')).read_text()
                check_format(root / name)
            else:
                raise AssertionError(f'inconsistent {name} was accepted')
            results[name + '_mismatch_refused'] = True
        results['passed'] = True
    finally:
        old.close()
        current.close()
        (root / 'results.json').write_text(json.dumps(results, indent=2) + '\n')
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--old-binary', type=Path, required=True)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    root = args.output.resolve()
    if not root.is_relative_to(Path('/tmp/mydb').resolve()):
        parser.error('--output must be below /tmp/mydb')
    root.mkdir(parents=True, exist_ok=False)
    print(json.dumps(run(args.old_binary.resolve(), args.binary.resolve(), root), indent=2))


if __name__ == '__main__':
    main()
