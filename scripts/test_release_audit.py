#!/usr/bin/env python3
"""Loopback release-audit regressions: protocol, persistence and interrupted events.

Uses private data and owned processes. The output directory must not exist.
"""
import argparse
from decimal import Decimal
import json
import mysql.connector
from pathlib import Path
import time

from test_native_readiness import Servers, free_port, query


def run(binary, root):
    servers = Servers(binary, root)
    result = {}
    try:
        port = free_port()
        options = dict(WB_CHECKPOINT_INTERVAL_MS='0', WB_CHECKPOINT_WAL_BYTES='0',
                       WB_DISK_RECOVERY_RESERVE_BYTES='16777216')
        process, c = servers.start('db', port, options)
        query(c, 'CREATE TABLE types(id INT PRIMARY KEY,f FLOAT,d DATETIME(6),t TIME(6))')
        query(c, "INSERT INTO types VALUES(1,0.1,'2024-06-30 00:00:00.500000','-00:00:00.500001'),(2,NULL,NULL,NULL)")
        expected = ((Decimal('0.1000000015'), Decimal('20240630000000.500000'), Decimal('-0.500001')),
                    (None, None, None))
        sql = 'SELECT CAST(f AS DECIMAL(20,10)),CAST(d AS DECIMAL(30,6)),CAST(t AS DECIMAL(20,6)) FROM types ORDER BY id'
        assert query(c, sql) == expected
        query(c, 'CREATE TABLE copies(id INT PRIMARY KEY,v DECIMAL(20,10),KEY(v))')
        query(c, 'INSERT INTO copies SELECT id,f FROM types')
        assert query(c, 'SELECT id FROM copies WHERE v=0.1000000015') == ((1,),)
        for expression in ["DATE_ADD('2024-06-30 00:00:00.5',INTERVAL 1 MICROSECOND)",
                           "TIMESTAMPADD(MICROSECOND,1,'2024-06-30 00:00:00.5')"]:
            assert query(c, f'SELECT CAST({expression} AS DECIMAL(30,6)),{expression}+0=20240630000000.5') == ((Decimal('20240630000000.500001'), 1),)
        # Preserve the existing ADDTIME input-FSP presentation. MySQL pads
        # string results to six places; wodenbase retains three here.
        assert query(c, "SELECT ADDTIME('2024-06-30 00:00:00.500','00:00:00.250')") == (('2024-06-30 00:00:00.750',),)
        assert query(c, "SELECT CHAR(65 USING utf16),CHAR(0x00410042 USING utf16),CHAR(65 USING utf32),YEARWEEK('0000-01-01')") == (('A','AB','A',1),)
        assert query(c, "SELECT CONVERT_TZ('2024-06-30 00:00:00.500','+00:00','+01:00')")[0][0].microsecond == 500000
        binary = mysql.connector.connect(host='127.0.0.1', port=port, user='root',
                                         password='root', database='test', autocommit=True,
                                         ssl_disabled=True)
        try:
            cursor = binary.cursor(prepared=True)
            cursor.execute(sql.replace('ORDER BY id', 'WHERE id=?'), (1,))
            assert cursor.fetchall() == [expected[0]]
            cursor.execute('SELECT CAST(DATE_ADD(?,INTERVAL 1 MICROSECOND) AS DECIMAL(30,6))',
                           ('2024-06-30 00:00:00.5',))
            assert cursor.fetchall() == [(Decimal('20240630000000.500001'),)]
            result['binary_prepared_conversions'] = True
            for command in ['CREATE GRAPH routes ANY PROPERTY GRAPH',
                            'SESSION SET GRAPH routes',
                            "INSERT (a:Station {code:'A'}),(b:Station {code:'B'}),(a)-[:LINK]->(b)",
                            'CREATE TABLE requests(pos INT PRIMARY KEY,station VARCHAR(10))',
                            "INSERT INTO requests VALUES(1,'A'),(2,'B')"]:
                query(c, command)
            graph = "SELECT destination FROM GRAPH_TABLE(routes FOR s IN TABLE (SELECT station FROM requests WHERE pos=?) MATCH (:Station {code:s.station})-[:LINK]->(n:Station) COLUMNS(CAST(n.code AS STRING) AS destination)) g ORDER BY destination LIMIT 1"
            for parameter in [1,2,1,1]:
                cursor.execute(graph, (parameter,))
                assert cursor.fetchall() == ([('B',)] if parameter == 1 else [])
            assert query(c, graph.replace('?', '1')) == (('B',),)
            result['graph_text_and_binary_seeds'] = True
            cursor.close()
        finally:
            binary.close()
        result['protocol_conversions'] = True
        query(c, 'ALTER SYSTEM CHECKPOINT')
        c.close()
        process.kill()
        process.wait(timeout=15)
        process, c = servers.start('db', port, options)
        assert query(c, sql) == expected
        assert query(c, 'SELECT id FROM copies WHERE v=0.1000000015') == ((1,),)
        result['restart_and_index_readback'] = True
        query(c, 'CREATE TABLE evlog(v INT)')
        query(c, 'SET GLOBAL event_scheduler=ON')
        query(c, "CREATE EVENT interrupted ON SCHEDULE EVERY 1 HOUR STARTS CURRENT_TIMESTAMP+INTERVAL 2 SECOND ON COMPLETION PRESERVE DO BEGIN INSERT INTO evlog VALUES(1); DO SLEEP(8); INSERT INTO evlog VALUES(2); END")
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if query(c, 'SELECT * FROM evlog') == ((1,),):
                break
            time.sleep(.05)
        else:
            raise AssertionError('event did not start')
        assert query(c, "SELECT LAST_EXECUTED IS NOT NULL FROM information_schema.events WHERE EVENT_NAME='interrupted'") == ((1,),)
        process.kill()
        process.wait(timeout=15)
        c.close()
        process, c = servers.start('db', port, options)
        time.sleep(2)
        assert query(c, 'SELECT * FROM evlog') == ((1,),), 'interrupted occurrence was replayed'
        assert query(c, "SELECT LAST_EXECUTED IS NOT NULL FROM information_schema.events WHERE EVENT_NAME='interrupted'") == ((1,),)
        query(c, 'SET GLOBAL event_scheduler=OFF')
        result['event_start_survives_mid_body_crash'] = True
        result['passed'] = True
    finally:
        servers.close()
        (root / 'results.json').write_text(json.dumps(result, indent=2) + '\n')
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    root = args.output.resolve()
    if not root.is_relative_to(Path('/tmp/mydb').resolve()):
        parser.error('--output must be below /tmp/mydb')
    root.mkdir(parents=True, exist_ok=False)
    print(json.dumps(run(args.binary.resolve(), root), indent=2))


if __name__ == '__main__':
    main()
