#!/usr/bin/env python3
"""Run two jieba_rebuild_bench workers serially and compare online write tails."""

import argparse
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import sys


def summarize(rows, runs):
    """Keep every trial. Never pool unequal-length runs or average maxima."""
    if not runs:
        raise ValueError("missing benchmark trials")
    trials = []
    for run in runs:
        if (run["rows"] != rows or not run["reopen_verified"]
                or run["committed_inserts"] <= 0
                or run["captured_entries"] <= 0
                or run["captured_entries"] != run["replayed_rows"]):
            raise ValueError(f"invalid online rebuild at {rows} rows")
        trial = dict(run)
        worst = trial.pop("slowest")[0]
        if worst["insert_us"] != trial["insert_max_us"]:
            raise ValueError("slowest sample does not match maximum")
        trial["worst_id"] = worst["id"]
        trial["worst_start_us"] = worst["start_us"]
        trials.append(trial)
    fields = ("insert_p50_us", "insert_p95_us", "insert_p99_us", "insert_p999_us",
              "insert_max_us", "read_p99_us", "rebuild_ms", "publish_us")
    totals = ("committed_inserts", "over_5ms", "over_10ms", "over_50ms", "over_100ms")
    return {
        "median": {k: median(t[k] for t in trials) for k in fields},
        "total": {k: sum(t[k] for t in trials) for k in totals},
        "trials": trials,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--worker", type=Path, required=True)
    parser.add_argument("--rows", nargs="+", type=int, default=[10000, 100000, 1000000])
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument("--samples-dir", type=Path, help="new directory for per-write CSVs")
    parser.add_argument("--cross-check", action="store_true",
                        help="also run before/after/after/before at the largest scale")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.trials < 1 or len(set(args.rows)) != len(args.rows):
        parser.error("use positive trials and distinct row counts")
    if args.samples_dir:
        args.samples_dir.mkdir(parents=True)
    env = dict(os.environ, WB_PARALLEL_DEGREE="1")
    env.pop("WB_REBUILD_SAMPLES", None)
    workers = {"before": args.baseline, "after": args.worker}

    def measure(name, n, i):
        tag = f"{name}-{n}-{i}"
        if args.samples_dir:
            env["WB_REBUILD_SAMPLES"] = str(args.samples_dir / f"{tag}.csv")
        result = subprocess.check_output([workers[name].resolve(), str(n)], env=env)
        run = json.loads(result)
        print(tag, "max_us", run["insert_max_us"], file=sys.stderr)
        return run

    results = {n: {} for n in args.rows}
    for name in workers:
        for n in args.rows:
            runs = [measure(name, n, i) for i in range(1, args.trials + 1)]
            results[n][name] = summarize(n, runs)
    if args.cross_check:
        n = max(args.rows)
        extra = {name: [] for name in workers}
        for name in ("before", "after", "after", "before"):
            extra[name].append(measure(name, n, args.trials + len(extra[name]) + 1))
        results[n]["cross_check"] = {k: summarize(n, v) for k, v in extra.items()}
    args.output.write_text(json.dumps(results, indent=2, allow_nan=False) + "\n",
                           encoding="utf-8")


if __name__ == "__main__":
    main()
