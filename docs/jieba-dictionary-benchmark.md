# Jieba dictionary benchmark

On one million synthetic documents, the industrial dictionary raised
nDCG@10 from 0.6904 to 0.7555. Adding eight user words
at frequency 500,000 raised it to 0.8170. Full precision moved from
55.03% to 90.01% and full recall from 86.88%
to 78.12%. The phase-two worker and the new default returned
identical candidates and ordered top-ten IDs at all three scales.
The width-two ngram index had the highest overall nDCG@10 (0.8812).
It reached 88.0% P@10, compared with 98.25% for the high-frequency
Jieba profile.

- **Domain words.** For 电机过热 the default returned 37,508
  hits. The industrial profile returned 12.
  It discarded partial matches and lost the separated forms in this fixture.
- **Frequency.** Changing the eight weights from 1 to 500,000 affected the
  hit count for 1 of 40 queries. For 滚珠丝杠副, the count went from
  12,508 to 12.
  Evaluate frequencies on independent relevance judgments before deployment.
- **Limits.** The high-frequency profile still returned
  25,000 hits for 粤B12345. Dictionary entries
  apply to Han runs, so a mixed code can still match through one component.
  Use equality for identifiers. The width-two parsers returned no results
  for the four single-character queries.
- **Latency.** Default and high-frequency P50 were 245.5 and
  251.2 μs respectively. Their P95 values were 11239.2
  and 4166.5 μs. At 10,000 and 100,000 rows, the high-frequency
  profile had a higher median than the default. The dictionary runs query
  a newly replaced index while the control queries the initial tree.
  This measures the two workflows together with their different candidate
  counts and cache state.

## Method

The tested engine is commit `bcd9124c`. The second-phase binary was kept
from the original [baseline run](chinese-search-benchmark.md). Its SHA-256
digest matches the phase-two primary worker in all three archived reports.

This extends the [Chinese search benchmark](chinese-search-benchmark.md)
with eight manufacturing queries. Each run uses the same 40 queries, the
same labeled rows and the same near misses for every mode. There are
16 positives per query, eight direct mentions, four in running text and
four separated or related forms. Only the number of negatives increases
with scale. The extra words were chosen to exercise this dictionary.
These are synthetic workload measurements, with no independent holdout set.

| Mode | Query and dictionary policy |
|---|---|
| Phase 2 | Previous Release binary, commit `c7edf357`, primary query mode |
| Default | Current Release binary, same primary mode and base dictionary |
| Industrial | Primary mode with the built-in industrial profile |
| Custom 1 | Industrial plus eight compound words at frequency 1 |
| Custom 500k | Identical overlay with each frequency raised to 500,000 |
| mixed (2), ngram (2) | Current Release binary with two-character windows |

The custom words are 数控机床主轴, 主轴轴承座, 智能装配单元, 陶瓷主轴模组,
齿轮箱异响, 直线导轨滑块, 滚珠丝杠副 and 液压缸总成. Frequencies affect Jieba
path selection. All Jieba modes use Search postings, primary query terms
and the same BM25 parameters. The worker verifies that default candidate
IDs and ranked top-ten IDs agree with phase 2 before writing the report.

On Apple M4, 32 GiB, macOS 26.5.1 and Rust 1.95.0, each trial starts a
new process and temporary database. SQL runs through the embedded engine
with the default allocator feature, `utf8mb4_0900_ai_ci` and parallel degree
one. Each dictionary variant first builds the base index, then times an
online replacement on the same heap. Replacement includes the first use of
the new dictionary. File size is the active posting tree after checkpoint,
excluding retired generations, WAL, heap, counters and dictionary memory.
After ranking, a batch UPDATE and DELETE each affect 1,000 rows. Restore
times cover rebuilding the earlier dictionary on the remaining rows. The earlier dictionary can
still be cached. The DDL timer stops before verification.

Quality metrics are macro averages. Precision and recall without a cutoff
use all matches. P@10 includes empty slots and R@10 has a 62.5% ceiling.
nDCG@10 uses graded gains. Query latency covers materialized top-ten SQL
results ordered by score and primary key. Each variant runs two warmup
rounds. Reported P50, P95 and P99 are pooled nearest-rank quantiles.
Build, mutation and restore times are trial medians. Single-trial numbers
at the two larger scales are indicative. During the million-row run the
system clock advanced by much more than the measured elapsed time between
some logged statements, including the industrial, phase-two and mixed runs.
Each statement was timed with Rust's monotonic clock. Machine load and
time gaps make fine timing differences unreliable. Compare candidate counts
and rankings independently from these timings. The separate concurrent run uses
a different workload and includes no ranking measurements.

## Results

### 1,000,000 documents

[Raw data](jieba-dictionary-1000000.json) · 1 trial per mode · 10 timed rounds per query

| Mode | P@10 | R@10 | nDCG@10 | Precision | Recall | Mean hits |
|---|---:|---:|---:|---:|---:|---:|
| Phase 2 | 98.50% | 61.56% | 0.6904 | 55.027% | 86.88% | 14696.0 |
| Default | 98.50% | 61.56% | 0.6904 | 55.027% | 86.88% | 14696.0 |
| Industrial | 98.25% | 61.41% | 0.7555 | 72.516% | 82.50% | 9072.3 |
| Custom 1 | 98.25% | 61.41% | 0.8108 | 87.510% | 78.75% | 2823.7 |
| Custom 500k | 98.25% | 61.41% | 0.8170 | 90.006% | 78.12% | 2511.3 |
| mixed (2) | 87.00% | 54.37% | 0.8288 | 0.054% | 90.00% | 29067.7 |
| ngram (2) | 88.00% | 55.00% | 0.8812 | 0.049% | 90.00% | 39333.3 |

| Mode | P50 μs | P95 μs | P99 μs | Rebuild ms | Restore ms | Index MiB | Update ms | Delete ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Phase 2 | 322.4 | 20466.5 | 25542.5 | — | — | 343.00 | 135.9 | 58.6 |
| Default | 245.5 | 11239.2 | 12582.1 | — | — | 343.00 | 71.5 | 34.1 |
| Industrial | 665.0 | 26959.4 | 37759.6 | 25948.3 | 46619.5 | 360.02 | 285.1 | 101.8 |
| Custom 1 | 248.6 | 4203.0 | 8009.1 | 21160.2 | 26505.1 | 360.02 | 170.1 | 43.6 |
| Custom 500k | 251.2 | 4166.5 | 8454.9 | 20860.6 | 27019.9 | 360.02 | 181.3 | 87.7 |
| mixed (2) | 8428.4 | 23176.6 | 26499.1 | — | — | 374.23 | 100.5 | 52.9 |
| ngram (2) | 5656.8 | 21920.8 | 44725.4 | — | — | 504.69 | 145.5 | 31.9 |

#### Topic breakdown

Each cell gives nDCG@10, full recall and median latency in microseconds.

| Topic | Default | Industrial | Custom 1 | Custom 500k |
|---|---:|---:|---:|---:|
| 单字 | 0.865 / 75.0% / 130 | 0.874 / 75.0% / 607 | 0.874 / 75.0% / 271 | 0.874 / 75.0% / 275 |
| 地名机构 | 0.869 / 75.0% / 127 | 0.870 / 75.0% / 606 | 0.870 / 75.0% / 215 | 0.870 / 75.0% / 223 |
| 工业词 | 0.797 / 79.2% / 170 | 0.840 / 75.0% / 606 | 0.840 / 75.0% / 237 | 0.840 / 75.0% / 245 |
| 技术词 | 0.834 / 79.2% / 123 | 0.842 / 79.2% / 575 | 0.842 / 79.2% / 240 | 0.842 / 79.2% / 232 |
| 混合编码 | 0.393 / 100.0% / 3245 | 0.381 / 100.0% / 10927 | 0.381 / 100.0% / 4203 | 0.381 / 100.0% / 4167 |
| 组合词 | 0.584 / 95.8% / 3810 | 0.903 / 75.0% / 562 | 0.903 / 75.0% / 227 | 0.903 / 75.0% / 212 |
| 自定义 | 0.510 / 100.0% / 6913 | 0.559 / 96.9% / 15288 | 0.835 / 78.1% / 297 | 0.867 / 75.0% / 275 |

### 100,000 documents

[Raw data](jieba-dictionary-100000.json) · 1 trial per mode · 10 timed rounds per query

| Mode | P@10 | R@10 | nDCG@10 | Precision | Recall | Mean hits |
|---|---:|---:|---:|---:|---:|---:|
| Phase 2 | 98.75% | 61.72% | 0.6866 | 55.269% | 86.88% | 1477.2 |
| Default | 98.75% | 61.72% | 0.6866 | 55.269% | 86.88% | 1477.2 |
| Industrial | 98.50% | 61.56% | 0.7534 | 72.662% | 82.50% | 916.0 |
| Custom 1 | 98.50% | 61.56% | 0.8118 | 87.596% | 78.75% | 292.4 |
| Custom 500k | 98.50% | 61.56% | 0.8190 | 90.064% | 78.12% | 261.3 |
| mixed (2) | 87.00% | 54.37% | 0.8323 | 0.534% | 90.00% | 2911.4 |
| ngram (2) | 90.00% | 56.25% | 0.8923 | 0.485% | 90.00% | 3800.4 |

| Mode | P50 μs | P95 μs | P99 μs | Rebuild ms | Restore ms | Index MiB | Update ms | Delete ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Phase 2 | 131.4 | 1029.2 | 1082.7 | — | — | 34.34 | 56.6 | 32.0 |
| Default | 135.7 | 1022.5 | 1137.8 | — | — | 34.34 | 56.2 | 32.8 |
| Industrial | 325.7 | 1287.3 | 1958.9 | 1914.3 | 1831.6 | 36.08 | 63.0 | 41.0 |
| Custom 1 | 453.2 | 1144.9 | 1638.5 | 1894.9 | 1781.9 | 36.08 | 64.0 | 39.3 |
| Custom 500k | 343.8 | 891.5 | 1147.1 | 1941.9 | 1827.9 | 36.08 | 64.3 | 40.3 |
| mixed (2) | 649.1 | 1305.0 | 1499.4 | — | — | 37.47 | 55.9 | 29.5 |
| ngram (2) | 656.8 | 2655.5 | 3590.8 | — | — | 50.38 | 104.6 | 29.3 |

### 10,000 documents

[Raw data](jieba-dictionary-10000.json) · 3 trials per mode · 15 timed rounds per query

| Mode | P@10 | R@10 | nDCG@10 | Precision | Recall | Mean hits |
|---|---:|---:|---:|---:|---:|---:|
| Phase 2 | 98.50% | 61.56% | 0.6772 | 57.644% | 86.88% | 155.4 |
| Default | 98.50% | 61.56% | 0.6772 | 57.644% | 86.88% | 155.4 |
| Industrial | 98.50% | 61.56% | 0.7539 | 74.091% | 82.50% | 100.4 |
| Custom 1 | 98.50% | 61.56% | 0.8075 | 88.431% | 78.75% | 39.3 |
| Custom 500k | 98.50% | 61.56% | 0.8149 | 90.630% | 78.12% | 36.3 |
| mixed (2) | 87.00% | 54.37% | 0.8289 | 5.214% | 90.00% | 295.8 |
| ngram (2) | 90.00% | 56.25% | 0.8868 | 4.760% | 90.00% | 370.0 |

| Mode | P50 μs | P95 μs | P99 μs | Rebuild ms | Restore ms | Index MiB | Update ms | Delete ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Phase 2 | 114.5 | 227.5 | 245.0 | — | — | 3.47 | 41.4 | 27.3 |
| Default | 117.3 | 231.3 | 256.6 | — | — | 3.47 | 43.3 | 27.9 |
| Industrial | 205.0 | 386.6 | 436.0 | 243.0 | 163.4 | 3.64 | 45.7 | 29.8 |
| Custom 1 | 203.8 | 333.3 | 364.8 | 244.1 | 166.5 | 3.64 | 43.1 | 31.1 |
| Custom 500k | 204.7 | 332.2 | 386.4 | 243.7 | 159.4 | 3.64 | 42.5 | 29.7 |
| mixed (2) | 213.6 | 307.7 | 335.5 | — | — | 3.78 | 45.3 | 29.8 |
| ngram (2) | 211.0 | 483.6 | 599.2 | — | — | 4.91 | 66.6 | 26.5 |

## Concurrent rebuild

One writer inserts a new document and an independent reader checks the committed row using MATCH and its ID. The loop sleeps 2 ms between iterations and stops at cutover. The worker checks the count of all marker terms and all exact industrial matches after publication and again after reopening. DDL timers come from the engine job history. Publication time excludes earlier barrier waits. One run per scale, with no attempt to saturate the writer.

| Source rows | Inserts | Rebuild ms | Prepare μs | Publish μs | Write P50 μs | Write P95 μs | Write P99 μs | Write max μs |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 1,000,000 | 5048 | 17379.8 | 11678.0 | 1170.0 | 249.8 | 591.5 | 2959.8 | 470605.5 |
| 100,000 | 520 | 1772.0 | 14790.0 | 406.0 | 220.0 | 713.5 | 2826.1 | 121170.1 |
| 10,000 | 49 | 248.2 | 10199.0 | 957.0 | 319.4 | 999.3 | 5662.2 | 5662.2 |

[Online job and latency data](jieba-dictionary-online.json)

### Preloading and write latency

The same concurrent workload also ran against the [earlier build](jieba-dictionary-cold.json) at commit `944c40e8`. That build loaded the new trie on first use. Commit `bcd9124c` admits and loads both revisions before installing write capture. The writer starts after prepare. Maxima are individual observations, with a different number of inserts in each run. They do not establish a bound on write stalls.

| Rows | Earlier max ms | Preloaded max ms | Earlier P99 ms | Preloaded P99 ms |
|---:|---:|---:|---:|---:|
| 1,000,000 | 410.973 | 470.605 | 2.447 | 2.960 |
| 100,000 | 67.958 | 121.170 | 4.420 | 2.826 |
| 10,000 | 67.332 | 5.662 | 67.332 | 5.662 |

The preloaded million-row build captured and replayed 20,192 index entries from 5,048 committed inserts. Its slowest insert took 470.6 ms even though publication itself took 1.17 ms. These timers cover different parts of the operation. The runs do not isolate the cause of the outlier.

### Online rebuild tail latency

At one million rows the median of three peak INSERT latencies fell from
354.72 ms to 11.22 ms (96.8% lower). The worst observation across all
three trials fell from 399.69 ms to 49.27 ms. The new build took 16.67 s
at the median, up 4.3% from 15.98 s. Median write P99 rose from 1.28 to
1.37 ms. The improvement was concentrated in the longest stalls.

#### Where the writer waited

The original 470.6 ms observation has no thread trace. A separate diagnostic
run of the same million-row workload on `f85b3fac` started macOS `sample`
when an insert was still running after 14 ms. Insert 1,004,905 started
17.117 s into the run. DDL history showed `INDEX_BUILD` on both sides of
the stall. The profiler recorded these call paths.

```text
Writer (121 samples)
  insert_rows_detailed_with_hints
  lock_unique_keys_for_rows
  lock_unique_keys_nonblocking
  RawRwLock::lock_exclusive_slow
  _pthread_cond_wait

Rebuild (121 samples in unlock_txn)
  build_online_fulltext_statistics
  commit_txn_with_unlock_hook
  commit_txn_deferred_with_vector_maintenance
  LockManager::unlock_txn
  release_held_lock
```

Each document contributes a distinct code such as `R0000001`. Creating a
new BM25 document-frequency row reserves a primary key in the counter
table. The old scan flushed groups of 256 counters into a **single**
transaction. During commit, [the caller](../src/storage/core/database/txn_ops.rs)
holds the lock manager's write guard while
[`unlock_txn`](../src/storage/txn.rs) walks the entire lock log. Its
1,024-entry diagnostic groups never release the guard. Even a writer
reserving an unrelated primary key needs this guard. The sampled stall
happened before the durability flush for that commit and before catch-up
and publication. Profiling changes timings, so this run is excluded below.

[Online statistics construction](../src/storage/core/database/fulltext_statistics.rs)
now budgets at most 2,048 counter reservations per private transaction,
including a conservative charge for each shard header. The budget spans
page ranges and can split a single document. Only the writer transaction
rotates. The prepared read snapshot, separate DML shards and atomic
publication fence stay in place. More frequent commits can add WAL and
flush work. The limit bounds lock cleanup work per commit and provides
no wall-clock latency guarantee.

#### Before and after

The comparison used Apple M4, 32 GiB, macOS 26.5.1, Rust 1.95.0, release
defaults and `WB_PARALLEL_DEGREE=1`. Both workers used the same SQL,
sampling loop and 2 ms sleep described above. Each run opened a fresh
database. All baseline runs (`f85b3fac`) preceded the fixed runs
(`3fa34ff8`). Within each version the sizes ran in ascending order.
Only inserts started after prepare while the job reported `INDEX_BUILD`
were timed. The next read waits for the insert to finish, so these are
closed-loop samples. A pause reduces the number of observations.

[Per-trial results and summaries](jieba-rebuild-latency.json) include the
slowest insert's ID and offset from DDL thread launch, counts above 5, 10, 50
and 100 ms, reader latency, replay counts and DDL timings. Each cell below
uses the median across three independent runs except where totals or
individual maxima are shown. Percentiles use nearest rank within each run.
A short run with fewer than 100 inserts has P99 equal to its maximum.

| Rows | Build | Write P50 ms | P95 ms | P99 ms | P99.9 ms | Median max ms | Read P99 ms | Rebuild ms |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 1,000,000 | Before | 0.187 | 0.386 | 1.281 | 7.417 | 354.721 | 1.102 | 15979.1 |
| 1,000,000 | After | 0.264 | 0.641 | 1.372 | 7.245 | 11.224 | 1.785 | 16671.1 |
| 100,000 | Before | 0.207 | 0.374 | 2.788 | 32.868 | 32.868 | 0.520 | 1630.5 |
| 100,000 | After | 0.250 | 0.533 | 0.958 | 4.468 | 4.468 | 0.826 | 1621.1 |
| 10,000 | Before | 0.316 | 0.953 | 4.538 | 4.538 | 4.538 | 0.934 | 228.7 |
| 10,000 | After | 0.357 | 0.739 | 2.825 | 2.825 | 2.825 | 0.967 | 237.7 |

| Rows | Build | Peak 1 ms | Peak 2 ms | Peak 3 ms | Writes total | >10 ms | >50 ms | >100 ms |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 1,000,000 | Before | 399.694 | 345.461 | 354.721 | 14,545 | 7 | 3 | 3 |
| 1,000,000 | After | 8.162 | 11.224 | 49.268 | 14,677 | 6 | 0 | 0 |
| 100,000 | Before | 50.521 | 32.682 | 32.868 | 1,550 | 6 | 1 | 0 |
| 100,000 | After | 23.699 | 2.470 | 4.468 | 1,556 | 1 | 0 | 0 |
| 10,000 | Before | 4.985 | 2.416 | 4.538 | 146 | 0 | 0 | 0 |
| 10,000 | After | 2.825 | 2.789 | 3.959 | 147 | 0 | 0 | 0 |

In the three baseline million-row runs the slowest writes started about
97% of the way through the build and returned 98–107 ms before DDL
completion. Publication took just 0.36–0.63 ms. After the fix the three
peaks started at 12.77, 10.18 and 7.53 s. The last one reached 49.27 ms.
Reader P99 rose from 1.10 to 1.79 ms, with the worst read rising from
16.10 to 32.63 ms. There is no stack trace for these residual peaks.
The run with a 23.70 ms write at 100,000 rows is also included.

#### Run-order cross-check

Four additional million-row runs used the order before, after, after,
before. Their results are separate from the tables above, under
`cross_check` in the JSON.

| Build | Peak write ms | Write P99 ms | Read P99 ms | Rebuild ms |
|---|---:|---:|---:|---:|
| Before | 409.003 | 1.890 | 1.648 | 16899.6 |
| After | 40.403 | 1.360 | 1.379 | 16257.2 |
| After | 20.944 | 1.115 | 1.698 | 16322.5 |
| Before | 400.010 | 2.006 | 1.375 | 16778.6 |

Across all five million-row runs per version, the median peak fell from
399.694 to 20.944 ms (94.8%). Every baseline run had one write above
100 ms. None of the 24,489 writes in the fixed runs exceeded 50 ms.
Writes above 10 ms increased from 9 of 24,374 to 11 of 24,489. The
five-run medians for write P99, read P99 and rebuild duration were
1.493 ms, 1.276 ms and 16.49 s before, and 1.360 ms, 1.698 ms and
16.32 s after. The direction of the change in write P99 and total
duration depends on the run group. The repeatable result is elimination
of the large end-of-build spike in this workload. All 22 trials passed
the visibility, publication and reopen checks, with matching captured
and replayed entry counts.

#### Reproducing the latency comparison

To repeat the comparison, build the current driver against both engines.
The optional sample directory must be new. The worker writes CSV files
after the timed work and reopen checks finish.

```sh
base=$(mktemp -d)
git archive f85b3fac | tar -xf - -C "$base"
cp examples/jieba_rebuild_bench.rs "$base/examples/"
cargo build --locked --release --manifest-path "$base/Cargo.toml" --example jieba_rebuild_bench
cargo build --locked --release --example jieba_rebuild_bench
python3 scripts/jieba_rebuild_bench.py \
  --baseline "$base/target/release/examples/jieba_rebuild_bench" \
  --worker target/release/examples/jieba_rebuild_bench \
  --cross-check --samples-dir "$base/samples" --output "$base/comparison.json"
```

## Reproduction

Build the phase-two binary using its own embedded worker. The current
driver supplies identical inputs to both versions.

```sh
base=$(mktemp -d)
git archive c7edf357 | tar -xf - -C "$base"
cargo build --locked --release --manifest-path "$base/Cargo.toml" --example chinese_search_bench
cargo build --locked --release --example chinese_search_bench --example jieba_rebuild_bench
for rows in 10000 100000 1000000; do
  rounds=10
  trials=1
  if [ "$rows" = 10000 ]; then rounds=15; trials=3; fi
  python3 scripts/chinese_search_bench.py --dictionary-workload \
    --baseline "$base/target/release/examples/chinese_search_bench" \
    --worker target/release/examples/chinese_search_bench \
    --modes primary_before primary industrial custom tuned mixed2 ngram2 \
    --rows "$rows" --rounds "$rounds" --trials "$trials" \
    --output "/tmp/jieba-dictionary-$rows.json"
  WB_PARALLEL_DEGREE=1 target/release/examples/jieba_rebuild_bench "$rows"
done
```

For DDL syntax, version retention and importing a local word list, see
[Jieba dictionaries and online rebuilds](fulltext-search.md#jieba-dictionaries-and-online-rebuilds).
