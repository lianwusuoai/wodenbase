#!/usr/bin/env python3
"""Compare Cartesian GIS workloads on wodenbase, MySQL 8 and PostgreSQL/PostGIS.

Use existing, dedicated test databases. Only random tables created by this run
are dropped. Install with pip install 'PyMySQL[rsa]==1.1.2' 'psycopg[binary]>=3.1'.
Local defaults (host 127.0.0.1, passwords read from the environment)
  wodenbase  4837  test      root      WB_PASSWORD (default root)
  mysql      3306  test      root      MYSQL_PASSWORD (default empty)
  pg         5432  postgres  postgres  PG_PASSWORD (default empty)
PostGIS must be enabled. MySQL size measurements require file-per-table
and access to information_schema.innodb_tablespaces.
Exit 0 for PASS, 1 for FAIL or PARTIAL (missing size), 2 for invalid arguments.
Full workload defaults to 1,000,000 rows per type (eight tables per engine).
Spatial joins: python3 scripts/spatial_bench.py --join-only --batch 500 --warmup 2
Distance: python3 scripts/spatial_bench.py --distance-only --engines wodenbase pg
Smoke test: python3 scripts/spatial_bench.py --rows 1000 --repeat 3 --warmup 1
"""

import argparse
import datetime
import hashlib
import json
import logging
import math
import os
import platform
import random
import statistics
import struct
import subprocess
import sys
import threading
import time
import uuid
from concurrent.futures import ThreadPoolExecutor, wait
from contextlib import ExitStack, closing
from pathlib import Path

DEFAULTS = {
    "wodenbase": ("wb", 4837, "root", "test"),
    "mysql": ("mysql", 3306, "root", "test"),
    "pg": ("pg", 5432, "postgres", "postgres"),
}
SIMPLE = ("point", "linestring", "polygon")
CONCRETE = SIMPLE + ("multipoint", "multilinestring", "multipolygon", "geometrycollection")
KINDS = CONCRETE + ("geometry",)


def arguments(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--engines", nargs="+", choices=DEFAULTS, default=list(DEFAULTS))
    p.add_argument("--kinds", nargs="+", choices=KINDS, default=list(KINDS))
    p.add_argument("--rows", type=int, default=1_000_000, help="Initial rows per geometry type (default 1000000)")
    p.add_argument(
        "--mutation-rows", type=int,
        help="Rows per indexed insert, update and delete (default 10%% of --rows, minimum 1)",
    )
    focus = p.add_mutually_exclusive_group()
    focus.add_argument("--distance-only", action="store_true", help="Benchmark radius filters and distance ordering before and after indexing, skip mutations")
    focus.add_argument("--join-only", action="store_true", help="Benchmark zone joins before and after indexing, skip mutations")
    p.add_argument("--batch", type=int, default=250, help="Rows per autocommitted INSERT")
    p.add_argument("--seed", type=int, default=42)
    p.add_argument("--distribution", choices=("mixed", "uniform", "clustered"), default="mixed")
    p.add_argument("--vertices", type=int, default=8, help="Line or unclosed polygon vertices (3..256)")
    p.add_argument("--warmup", type=int, default=1, help="Untimed queries per client and case")
    p.add_argument("--repeat", type=int, default=10, help="Timed queries per client and case")
    p.add_argument("--clients", type=int, default=1, help="Concurrent readers, each with a connection")
    p.add_argument("--keep", action="store_true", help="Keep generated tables for inspection")
    p.add_argument(
        "--output",
        type=Path,
        default=Path("/tmp/mydb/spatial-bench"),
        help="Parent of a new report directory",
    )
    p.add_argument("--notes", default="", help="Server revisions, builds, hardware and settings")
    for engine, (prefix, port, user, db) in DEFAULTS.items():
        group = p.add_argument_group(engine)
        group.add_argument(f"--{prefix}-host", default="127.0.0.1")
        group.add_argument(f"--{prefix}-port", type=int, default=port)
        group.add_argument(f"--{prefix}-user", default=user)
        group.add_argument(f"--{prefix}-database", default=db)
    args = p.parse_args(argv)
    if min(args.rows, args.batch, args.repeat, args.clients) < 1 or args.warmup < 0:
        p.error("rows, batch, repeat and clients must be positive, warmup must be nonnegative")
    if args.mutation_rows is None:
        args.mutation_rows = max(1, args.rows // 10)
    if not 1 <= args.mutation_rows <= args.rows:
        p.error("mutation-rows must be between 1 and rows")
    if not 3 <= args.vertices <= 256:
        p.error("vertices must be between 3 and 256")
    if len(set(args.engines)) != len(args.engines) or len(set(args.kinds)) != len(args.kinds):
        p.error("duplicate engines or kinds")
    return args


def connect(engine, args):
    prefix = DEFAULTS[engine][0]
    settings = {k: getattr(args, prefix + "_" + k) for k in ("host", "port", "user")}
    db = getattr(args, prefix + "_database")
    password = os.getenv(prefix.upper() + "_PASSWORD", "root" if engine == "wodenbase" else "")
    if engine == "pg":
        import psycopg

        return psycopg.connect(
            **settings,
            dbname=db,
            password=password,
            autocommit=True,
            connect_timeout=10,
            prepare_threshold=None,
        )
    import pymysql

    return pymysql.connect(
        **settings, database=db, password=password, autocommit=True, charset="utf8mb4", connect_timeout=10
    )


def query(conn, sql):
    with conn.cursor() as cur:
        cur.execute(sql)
        return cur.fetchall() if cur.description else ()


def identify(conn, engine):
    version = query(conn, "SELECT VERSION()")[0][0]
    if engine == "pg":
        import psycopg

        postgis = query(conn, "SELECT PostGIS_Full_Version()")[0][0]
        return {"version": version, "postgis": postgis, "driver": "psycopg " + psycopg.__version__}
    import pymysql

    if ("wodenbase" in version.lower()) != (engine == "wodenbase"):
        raise ValueError(f"Unexpected server for {engine}: {version}")
    if engine == "mysql":
        query(conn, "SET SESSION information_schema_stats_expiry=0")
    return {"version": version, "driver": "PyMySQL " + pymysql.VERSION_STRING}


def shape(kind, x, y, vertices):
    """Return WKT and independently encoded little-endian WKB for the same coordinates."""
    if kind == "geometry":
        # The generic column stores all seven concrete types, including collections.
        kind = CONCRETE[(x + 3 * y) % len(CONCRETE)]
    if kind not in SIMPLE:
        if kind == "geometrycollection":
            parts = SIMPLE
        elif kind in CONCRETE:
            parts = (kind[5:],) * 2
        else:
            raise ValueError(f"Unknown geometry type {kind}")
        # Disjoint components avoid merging or invalid overlapping polygons.
        children = [shape(part, x, y + 40 * i, vertices) for i, part in enumerate(parts)]
        texts = [wkt if kind == "geometrycollection" else wkt[wkt.index("("):] for wkt, _ in children]
        header = struct.pack("<BII", 1, CONCRETE.index(kind) + 1, len(parts))
        return f"{kind.upper()}({','.join(texts)})", header + b"".join(binary for _, binary in children)
    if kind == "point":
        return f"POINT({x} {y})", struct.pack("<BIdd", 1, 1, x, y)
    if kind == "linestring":
        coords = [(x + 4 * i, y + 25 * (i % 2)) for i in range(vertices)]
        header = struct.pack("<BII", 1, 2, len(coords))
    else:
        # A monotone upper edge and a flat base. Counterclockwise, including triangles.
        coords = [(x, y), (x + 4 * (vertices - 1), y)]
        coords.extend((x + 4 * i, y + 20 + 5 * (i % 2)) for i in range(vertices - 2, 0, -1))
        coords.append(coords[0])
        header = struct.pack("<BIII", 1, 3, 1, len(coords))
    text = ",".join(f"{a} {b}" for a, b in coords)
    if kind == "polygon":
        text = f"({text})"
    return f"{kind.upper()}({text})", header + b"".join(struct.pack("<dd", *xy) for xy in coords)


def rows(kind, args):
    rng = random.Random(args.seed)
    # Fixed probes exercise interior, boundary, repeated MBRs and outliers.
    anchors = [(5000, 5000), (5100, 5000), (5000, 5000), (0, 0), (4900, 4900)]
    for i in range(1, args.rows + args.mutation_rows + 1):
        if i <= len(anchors):
            x, y = anchors[i - 1]
        elif args.distribution == "clustered" or (args.distribution == "mixed" and i % 2):
            c = rng.choice((2000, 5000, 8000))
            x, y = rng.randint(c - 400, c + 400), rng.randint(c - 400, c + 400)
        else:
            x, y = rng.randrange(10000), rng.randrange(10000)
        yield i, *shape(kind, x, y, args.vertices)


def geom(wkt):
    # Only internally generated integer coordinates enter SQL literals.
    return f"ST_GeomFromText('{wkt}',0)"


def window(lo, hi):
    return geom(f"POLYGON(({lo} {lo},{hi} {lo},{hi} {hi},{lo} {hi},{lo} {lo}))")


def cases(table, kind, pg, vertices=8):
    """Return the timed SQL and, for counts, a separate full membership check."""

    def bbox(box):
        return f"g && {box}" if pg else f"MBRIntersects(g,{box})"

    center = geom("POINT(5000 5000)")
    small = window(4900, 5100)
    distance = f"ST_Distance(g,{center})"
    filters = {
        "bbox": bbox(small),
        "intersects": f"ST_Intersects(g,{small})",
        "wide": f"ST_Intersects(g,{window(1000, 9000)})",
        "empty": f"ST_Intersects(g,{window(-500, -400)})",
        "within": f"ST_Within(g,{small})",
        "hole": "ST_Intersects(g,"
        + geom(
            "POLYGON((4800 4800,5200 4800,5200 5200,4800 5200,4800 4800),"
            "(4950 4950,4950 5050,5050 5050,5050 4950,4950 4950))"
        )
        + ")",
        "filtered": f"ST_Intersects(g,{small}) AND category=1",
        "radius_scan": f"{distance} <= 100",
        "radius_box": f"{bbox(small)} AND {distance} <= 100",
    }
    if kind in ("polygon", "multipolygon"):
        filters["contains"] = f"ST_Contains(g,{geom('POINT(5004 5005)')})"
    elif kind in ("linestring", "multilinestring"):
        filters["crosses"] = f"ST_Crosses(g,{small})"
    else:
        anchor = geom(shape(kind, 5000, 5000, vertices)[0])
        filters["equals"] = f"ST_Equals(g,{anchor})"
    for name, predicate in filters.items():
        tail = f" FROM {table} WHERE {predicate}"
        yield name, "SELECT COUNT(*)" + tail, "SELECT id" + tail
    zones = " UNION ALL ".join(
        f"SELECT {i} AS zone_id,{window(c - 100, c + 100)} AS box"
        for i, c in enumerate((2000, 5000, 8000), 1)
    )
    join = f" FROM {table} a JOIN ({zones}) z ON ST_Intersects(a.g,z.box)"
    yield "zone_join", "SELECT COUNT(*)" + join, "SELECT a.id,z.zone_id" + join
    yield "nearest_10", f"SELECT id FROM {table} ORDER BY {distance},id LIMIT 10", None
    yield (
        "page_wkb",
        (f"SELECT id,ST_AsBinary(g) FROM {table} WHERE {filters['intersects']} ORDER BY id LIMIT 50"),
        None,
    )


def digest(records):
    h = hashlib.sha256()
    for record in records:
        h.update(struct.pack("<Q", record[0]))
        if len(record) > 1:
            h.update(record[1])
    return h.hexdigest()


def membership_digest(conn, pg, sql, count, rows):
    """Stream unordered IDs into one byte per row, with a bit for each joined zone."""
    seen = bytearray(rows)
    hits = 0
    if pg:
        cursor = conn.cursor()
    else:
        from pymysql.cursors import SSCursor

        cursor = conn.cursor(SSCursor)
    with cursor as cur:
        if pg:
            records = cur.stream(sql)
        else:
            cur.execute(sql)
            records = cur
        for record in records:
            i = record[0] - 1
            zone = record[1] if len(record) == 2 else 0
            if not 0 <= i < rows or not 0 <= zone <= 3 or seen[i] & (1 << zone):
                raise ValueError(f"Unexpected or duplicate spatial hit {record}")
            seen[i] |= 1 << zone
            hits += 1
    if count != hits:
        raise ValueError(f"COUNT returned {count}, membership query returned {hits}")
    return hashlib.sha256(seen).hexdigest()


def measure(readers, pool, sql, args):
    barrier = threading.Barrier(len(readers))

    def worker(conn):
        try:
            for _ in range(args.warmup):
                query(conn, sql)
            barrier.wait()
            start = time.perf_counter()
            samples = []
            for i in range(args.repeat):
                t = time.perf_counter()
                result = query(conn, sql)
                samples.append((time.perf_counter() - t) * 1000)
                if i == 0:
                    first = result
                elif first != result:
                    raise ValueError(f"Unstable results for {sql}")
            return start, time.perf_counter(), samples, first
        except BaseException:
            barrier.abort()
            raise

    if pool:
        # Finish all reads before reusing the primary connection for DDL, even on failure.
        futures = [pool.submit(worker, conn) for conn in readers]
        wait(futures)
        for future in futures:
            if not isinstance(future.exception(), threading.BrokenBarrierError):
                future.result()
        runs = [future.result() for future in futures]
    else:
        runs = [worker(readers[0])]
    wall = max(r[1] for r in runs) - min(r[0] for r in runs)
    samples = sorted(ms for r in runs for ms in r[2])
    result = runs[0][3]
    if any(r[3] != result for r in runs):
        raise ValueError(f"Unstable results for {sql}")
    return result, {
        "samples_ms": samples,
        "p50_ms": statistics.median(samples),
        "p95_ms": samples[math.ceil(len(samples) * 0.95) - 1],
        "p99_ms": samples[math.ceil(len(samples) * 0.99) - 1],
        "qps": len(samples) / wall,
    }


def distance_cases(table, kind, engine, vertices):
    pg = engine == "pg"
    for case in cases(table, kind, pg, vertices):
        if case[0] in ("radius_scan", "radius_box", "nearest_10"):
            yield case
    center = geom("POINT(5000 5000)")
    if engine in ("wodenbase", "pg"):
        tail = f" FROM {table} WHERE ST_DWithin(g,{center},100)"
        yield "dwithin", "SELECT COUNT(*)" + tail, "SELECT id" + tail
    if pg:
        yield "pg_knn", f"SELECT id FROM {table} ORDER BY g <-> {center},id LIMIT 10", None


def read_suite(readers, pool, table, kind, engine, args, output):
    conn, pg = readers[0], engine == "pg"
    suite = (
        distance_cases(table, kind, engine, args.vertices)
        if args.distance_only else cases(table, kind, pg, args.vertices)
    )
    for name, sql, membership in suite:
        if args.join_only and name != "zone_join":
            continue
        result, metrics = measure(readers, pool, sql, args)
        entry = output[name] = dict(sql=sql, **metrics)
        if membership:
            entry["hits"] = result[0][0]
            entry["digest"] = membership_digest(conn, pg, membership, entry["hits"], args.rows)
        else:
            entry["hits"] = len(result)
            entry["digest"] = digest(result)
        with conn.cursor() as cur:
            cur.execute("EXPLAIN " + sql)
            entry["plan"] = [dict(zip([c[0] for c in cur.description], row)) for row in cur.fetchall()]
    if args.join_only:
        if not output["zone_join"]["hits"]:
            raise ValueError("Expected a match at the center anchor")
        return
    if args.distance_only:
        if not output["radius_scan"]["hits"] or output["nearest_10"]["hits"] != min(10, args.rows):
            raise ValueError("Unexpected center radius or nearest row count")
        if engine in ("wodenbase", "pg") and output["dwithin"]["digest"] != output["radius_scan"]["digest"]:
            raise ValueError("dwithin disagrees with radius_scan")
        if pg and output["pg_knn"]["digest"] != output["nearest_10"]["digest"]:
            raise ValueError("pg_knn disagrees with nearest_10")
    elif output["empty"]["hits"] or not output["intersects"]["hits"]:
        raise ValueError("Unexpected empty or center window result")
    if output["radius_box"]["digest"] != output["radius_scan"]["digest"]:
        raise ValueError("Bounding box changed the radius result")


def storage(conn, engine, table, count, wkb_bytes):
    """Keep dictionary counters separate from MySQL file-per-table measurements."""
    result = {"rows": count, "wkb_bytes": wkb_bytes}
    if engine == "pg":
        data, indexes = query(conn, f"SELECT pg_table_size('{table}'),pg_indexes_size('{table}')")[0]
    else:
        data, indexes = query(
            conn,
            "SELECT DATA_LENGTH,INDEX_LENGTH FROM information_schema.tables "
            f"WHERE table_schema=DATABASE() AND table_name='{table}'",
        )[0]
    total = int(data) + int(indexes)
    result.update(data_bytes=int(data), index_bytes=int(indexes), catalog_bytes=total)
    if engine == "mysql":
        from pymysql import MySQLError

        # InnoDB can omit SPATIAL pages from INDEX_LENGTH even after ANALYZE.
        total = None
        try:
            files = query(
                conn,
                "SELECT FILE_SIZE,ALLOCATED_SIZE FROM information_schema.innodb_tablespaces "
                f"WHERE NAME=CONCAT(DATABASE(),'/{table}')",
            )
            if len(files) == 1:
                total = int(files[0][0])
                result["allocated_bytes"] = int(files[0][1])
            else:
                result["warning"] = "No unique file-per-table tablespace"
        except MySQLError as exc:
            result["warning"] = str(exc)
    result.update(total_bytes=total, bytes_per_row=total / count if total is not None else None)
    return result


def analyze(conn, engine, table):
    if engine == "pg":
        query(conn, f"ANALYZE {table}")
    else:
        status = query(conn, f"ANALYZE TABLE {table}")
        if not status or str(status[-1][-1]).lower() != "ok":
            raise RuntimeError(f"ANALYZE failed: {status}")


def load(conn, table, source, count, batch):
    elapsed = 0
    for offset in range(0, count, batch):
        values = []
        for _ in range(min(count - offset, batch)):
            i, wkt, _ = next(source)
            values.append(f"({i},{i % 8},{geom(wkt)})")
        sql = f"INSERT INTO {table} VALUES " + ",".join(values)
        start = time.perf_counter()
        query(conn, sql)
        elapsed += time.perf_counter() - start
    return elapsed


def verify(conn, table, kind, args, changed=0, appended=0):
    """Bound client memory while checking every row against generated bytes."""
    source = rows(kind, args)
    moved = shape(kind, 20000, 20000, args.vertices)[1]
    size = 0
    count = args.rows + appended
    for offset in range(0, count, args.batch):
        end = min(count, offset + args.batch)
        records = query(
            conn,
            f"SELECT id,category,ST_SRID(g),ST_AsBinary(g) FROM {table} "
            f"WHERE id BETWEEN {offset + 1} AND {end} ORDER BY id",
        )
        if len(records) != end - offset:
            raise ValueError(f"Missing rows after id {offset}")
        for record in records:
            i, _, binary = next(source)
            expected = moved if i <= changed else binary
            if tuple(record) != (i, i % 8, 0, expected):
                raise ValueError(f"Incorrect id, category, SRID or WKB at id {i}")
            size += len(expected)
    if query(conn, f"SELECT COUNT(*) FROM {table}")[0][0] != count:
        raise ValueError("Unexpected row count")
    return size


def mutations(conn, table, kind, args, source, metrics):
    count = args.mutation_rows
    moved = geom(shape(kind, 20000, 20000, args.vertices)[0])
    update = f"UPDATE {table} SET g={moved} WHERE id <= {count}"
    delete = f"DELETE FROM {table} WHERE id > {args.rows}"
    probe = f"SELECT id FROM {table} WHERE ST_Intersects(g,{window(19000, 22000)})"
    original = f"SELECT COUNT(*) FROM {table} WHERE ST_Intersects(g,{window(-1, 12000)})"

    def check(n, total):
        ids = sorted(row[0] for row in query(conn, probe))
        if ids != list(range(1, n + 1)) or query(conn, original)[0][0] != total - n:
            raise ValueError("Spatial membership or cardinality mismatch after mutation")

    metrics["indexed_insert"] = load(conn, table, source, count, args.batch)
    check(0, args.rows + count)
    query(conn, "BEGIN")
    try:
        query(conn, update)
        query(conn, delete)
        check(count, args.rows)
    finally:
        start = time.perf_counter()
        query(conn, "ROLLBACK")
        metrics["rollback"] = time.perf_counter() - start
    check(0, args.rows + count)
    verify(conn, table, kind, args, appended=count)
    for name, sql in (("update", update), ("delete", delete)):
        start = time.perf_counter()
        query(conn, sql)
        metrics[name] = time.perf_counter() - start
        check(count, args.rows + (count if name == "update" else 0))


def run_kind(engine, readers, pool, kind, args, result):
    conn, pg = readers[0], engine == "pg"
    table = result["table"]
    col = f"geometry({kind},0) NOT NULL" if pg else f"{kind} NOT NULL SRID 0"
    suffix = " ENGINE=InnoDB" if engine == "mysql" else ""
    ddl = f"CREATE TABLE {table} (id BIGINT PRIMARY KEY,category INT NOT NULL,g {col}){suffix}"
    index = (
        f"CREATE INDEX {table}_sp ON {table} USING GIST (g)"
        if pg
        else f"CREATE SPATIAL INDEX {table}_sp ON {table} (g)"
    )
    result.update(ddl=ddl, index_ddl=index, seconds={}, storage={}, reads={})
    times = result["seconds"]
    source = rows(kind, args)
    query(conn, ddl)
    try:
        times["load"] = load(conn, table, source, args.rows, args.batch)
        for stage in ("base", "indexed", "changed"):
            if (args.join_only or args.distance_only) and stage == "changed":
                break
            print(f"  {kind} {stage}", flush=True)
            if stage == "indexed":
                start = time.perf_counter()
                query(conn, index)
                times["build_index"] = time.perf_counter() - start
            elif stage == "changed":
                mutations(conn, table, kind, args, source, times)
            analyze(conn, engine, table)
            changed = args.mutation_rows if stage == "changed" else 0
            size = verify(conn, table, kind, args, changed)
            result["storage"][stage] = storage(conn, engine, table, args.rows, size)
            if stage != "changed":
                result["reads"][stage] = {}
                read_suite(readers, pool, table, kind, engine, args, result["reads"][stage])
    finally:
        if not args.keep:
            query(conn, f"DROP TABLE {table}")
            result["dropped"] = True


def compare(report):
    errors = []
    for kind in report["settings"]["kinds"]:
        reference = {}
        for engine, server in report["servers"].items():
            data = server["tables"].get(kind, {})
            for stage, cases_by_name in data.get("reads", {}).items():
                for name, case in cases_by_name.items():
                    if "digest" not in case:
                        continue
                    key = f"{engine}/{stage}"
                    first, expected = reference.setdefault(name, (key, case["digest"]))
                    if case["digest"] != expected:
                        errors.append(f"{kind}/{name} mismatch between {first} and {key}")
    return errors


def markdown(report):
    cfg = report["settings"]
    servers = report["servers"]
    focused = cfg["join_only"] or cfg["distance_only"]
    lines = [
        "# Spatial benchmark",
        "",
        f"**{report['status']}** · {report['started']} · {report['platform']}",
        f"Runner revision `{report['revision']}` · Python {report['python']}",
        "",
        (
            f"{cfg['rows']:,} rows per type, {cfg['distribution']}, seed {cfg['seed']}, "
            f"{cfg['vertices']} vertices, batch {cfg['batch']}. "
            f"Reader count {cfg['clients']}, samples per reader {cfg['repeat']}, "
            f"warmup queries per reader {cfg['warmup']}."
        ),
        "",
        "Mutations skipped." if focused else f"Rows per indexed write operation: {cfg['mutation_rows']:,}.",
        cfg["notes"],
        "",
    ]
    for engine, server in servers.items():
        extension = server.get("postgis", "").split(" ", 1)[0].replace('POSTGIS="', "PostGIS ")
        lines.append(
            f"- {engine} {server.get('version', 'unavailable')} {server.get('driver', '')} {extension}".rstrip()
        )
    for msg in report["errors"] + report["warnings"]:
        lines.append(f"- {msg}")
    lines += [
        "",
        (
            "Storage uses wodenbase catalog pages, MySQL file-per-table length including slack, "
            "and PostgreSQL table plus index sizes. Growth includes any changes to allocation. "
            "Missing measurements are shown as —. WAL and shared logs are excluded."
        ),
        "",
        (
            "Reads include client fetch. Indexed means the index exists. Check EXPLAIN in "
            "report.json for the chosen access path. Writes use one client. "
            "Small runs and tail percentiles with few samples are diagnostic only."
        ),
    ]
    peers = [e for e in servers if e != "wodenbase" and "wodenbase" in servers]
    if peers:
        lines.append(
            "Ratios divide wodenbase elapsed time, total bytes or read p50 by the peer value. "
            "Below 1 means less time or space for wodenbase. Ratios require a successful run."
        )

    def header(label, suffix=""):
        columns = [e + suffix for e in servers] + ["WB / " + peer for peer in peers]
        lines.extend(["", f"| {label} | " + " | ".join(columns) + " |", "|---|" + "---:|" * len(columns)])

    def line(label, cells, metrics):
        by_server = dict(zip(servers, metrics))
        wb = by_server.get("wodenbase")
        for peer in peers:
            other = by_server[peer]
            valid = report["status"] == "PASS" and wb is not None and other and other > 0
            cells.append(f"{wb / other:.2f}×" if valid else "—")
        lines.append("| " + label + " | " + " | ".join(cells) + " |")

    for kind in cfg["kinds"]:
        tables = [s["tables"].get(kind, {}) for s in servers.values()]
        lines.extend(["", f"## {kind}"])
        header("Metric")
        for label in ("load", "build_index", "indexed_insert", "rollback", "update", "delete"):
            if focused and label not in ("load", "build_index"):
                continue
            count = cfg["rows"] if label in ("load", "build_index") else cfg["mutation_rows"]
            seconds = [t.get("seconds", {}).get(label) for t in tables]
            if label == "rollback":
                line("ROLLBACK (ms)", [f"{s * 1000:,.2f}" if s else "—" for s in seconds], seconds)
            else:
                line(
                    label + " (ms / rows/s)",
                    [f"{s * 1000:,.2f} / {count / s:,.0f}" if s else "—" for s in seconds],
                    seconds,
                )
        for stage in ("base", "indexed", "changed"):
            if focused and stage == "changed":
                break
            sizes = [t.get("storage", {}).get(stage, {}).get("total_bytes") for t in tables]
            line(
                stage + " (bytes / B per row)",
                [f"{b:,} / {b / cfg['rows']:.1f}" if b is not None else "—" for b in sizes],
                sizes,
            )
        growth = []
        for data in tables:
            storage = data.get("storage", {})
            a, b = (storage.get(s, {}).get("total_bytes") for s in ("base", "indexed"))
            growth.append(f"{b - a:+,}" if None not in (a, b) else "—")
        line("Growth at index build (bytes)", growth, [None] * len(tables))
        header("Read (hits)", " p50 / p95 ms / QPS")
        for stage in ("base", "indexed"):
            runs = [t.get("reads", {}).get(stage, {}) for t in tables]
            for name in dict.fromkeys(k for run in runs for k in run):
                entries = [run.get(name, {}) for run in runs]
                hits = {c["hits"] for c in entries if "hits" in c}
                count = hits.pop() if len(hits) == 1 else "see JSON"
                line(
                    f"{stage} {name} ({count})",
                    [
                        f"{c['p50_ms']:.3f} / {c['p95_ms']:.3f} / {c['qps']:,.1f}" if "digest" in c else "—"
                        for c in entries
                    ],
                    [c.get("p50_ms") for c in entries],
                )
    return "\n".join(lines) + "\n"


def main(argv=None):
    args = arguments(argv)
    token = uuid.uuid4().hex[:12]
    folder = args.output / token
    folder.mkdir(parents=True)
    try:
        revision = subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=Path(__file__).parent, stderr=subprocess.DEVNULL, text=True
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        revision = "unknown"
    report = {
        "settings": vars(args),
        "revision": revision,
        "script_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        "python": platform.python_version(),
        "platform": platform.platform(),
        "started": datetime.datetime.now().astimezone().isoformat(),
        "servers": {engine: {"tables": {}} for engine in args.engines},
        "errors": [],
        "warnings": [],
        "status": "INCOMPLETE",
    }
    print(f"Reports in {folder}", flush=True)

    def save():
        (folder / "report.json").write_text(
            json.dumps(report, indent=2, default=str) + "\n", encoding="utf-8"
        )
        (folder / "summary.md").write_text(markdown(report), encoding="utf-8")

    save()
    for engine, server in report["servers"].items():
        print(engine, flush=True)
        try:
            with ExitStack() as stack:
                readers = [stack.enter_context(closing(connect(engine, args))) for _ in range(args.clients)]
                server.update(identify(readers[0], engine))
                pool = stack.enter_context(ThreadPoolExecutor(args.clients)) if args.clients > 1 else None
                for kind in args.kinds:
                    table = f"sb_{token}_{kind}"
                    result = server["tables"][kind] = {"table": table}
                    try:
                        run_kind(engine, readers, pool, kind, args, result)
                    except Exception as exc:
                        logging.getLogger(__name__).exception("Failed on %s/%s", engine, kind)
                        report["errors"].append(f"{engine}/{kind} {type(exc).__name__} {exc}")
                    for stage, size in result.get("storage", {}).items():
                        if "warning" in size:
                            report["warnings"].append(f"{engine}/{kind}/{stage} {size['warning']}")
                    save()
        except Exception as exc:
            logging.getLogger(__name__).exception("Failed on %s", engine)
            report["errors"].append(f"{engine} {type(exc).__name__} {exc}")
    report["errors"].extend(compare(report))
    report["status"] = "FAIL" if report["errors"] else "PARTIAL" if report["warnings"] else "PASS"
    save()
    for msg in report["errors"] + report["warnings"]:
        print(msg, file=sys.stderr)
    print(f"{report['status']}  {folder / 'summary.md'}")
    return int(report["status"] != "PASS")


if __name__ == "__main__":
    sys.exit(main())
