#!/usr/bin/env python3
"""Linux fast-alloc regression. Uses disposable loopback instances only."""
import argparse
import os
from pathlib import Path
import sys
import tempfile
import time

from bench_workload_priority import Server, connect, statement

COLUMNS = ("SELECT TABLE_NAME, COLUMN_NAME FROM information_schema.COLUMNS "
           "WHERE TABLE_SCHEMA='mysql' AND COLUMN_NAME IN ('user','host')")


def status(cursor):
    return {k.lower(): int(v) for k, v in
            statement(cursor, "SHOW GLOBAL STATUS LIKE 'Wb_workload_%'")}


def memory(cursor):
    return dict(statement(cursor, "SELECT metric_name,metric_value "
                          "FROM information_schema.WB_ENGINE_STATUS WHERE metric_name IN "
                          "('connection_reactors','process_thp_policy','process_anon_huge_pages_bytes',"
                          "'reactor_heap_collections','memory_pressure_backoff')"))


def check(binary, root, override):
    options = {"WB_ROOT_PASSWORD": "root", "WB_MEMORY_TARGET": "32M"}
    if override:
        options["WB_TOKIO_WORKERS"] = "73"
    server = Server(binary, root / "data", root / "server.log", overrides=options)
    try:
        with connect(server.port) as owner, owner.cursor() as cur:
            metrics = memory(cur)
            workers = int(metrics["connection_reactors"])
            assert 16 <= workers <= 64 if not override else workers == 73, metrics
            if "MIMALLOC_ALLOW_THP" not in os.environ:
                assert metrics["process_thp_policy"] == "disabled", metrics
            expected = statement(cur, COLUMNS)
            assert expected and all(name.lower() in ("host", "user") for _, name in expected)
            before = status(cur)
            for _ in range(16):
                with connect(server.port) as other, other.cursor() as q:
                    assert statement(q, COLUMNS) == expected
            after = status(cur)
            assert after["wb_workload_normal_completed"] - before["wb_workload_normal_completed"] == 16, (before, after)
            for cls in ("normal", "low"):
                assert after[f"wb_workload_{cls}_cancelled"] == before[f"wb_workload_{cls}_cancelled"]
                assert after[f"wb_workload_{cls}_active"] == after[f"wb_workload_{cls}_queued"] == 0
            # A 32 MiB soft target is below the warmed process footprint.
            # A parked connection must not prevent owner-thread collection.
            deadline = time.monotonic() + 12
            while time.monotonic() < deadline:
                time.sleep(.6)
                end = memory(cur)
                if int(end["reactor_heap_collections"]) >= workers:
                    break
            assert int(end["reactor_heap_collections"]) >= workers, end
            assert statement(cur, "SELECT 1") == ((1,),)
            print("PASS", end, flush=True)
    finally:
        server.close()
    assert server.process.returncode == 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    args = parser.parse_args()
    if sys.platform != "linux":
        parser.error("Requires Linux and the default fast-alloc feature")
    for explicit in (False, True):
        with tempfile.TemporaryDirectory() as directory:
            check(args.binary.resolve(), Path(directory), explicit)
