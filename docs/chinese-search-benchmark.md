# Chinese FULLTEXT search benchmark

At one million synthetic documents, Jieba primary reduced median top-10
latency from 4.72 ms to 0.113 ms and raised mean full precision from 12.55%
to 68.77% relative to phase 1. Full recall fell from 96.9% to 83.6%.
The top ten IDs and their order stayed identical for all 32 queries at
all three scales. The benefit came from avoiding large posting lists for
subwords. This workload showed no top-ten ranking gain over phase 1.

- **Choose primary for selective dictionary words.** For `北京大学`, the
  match count fell from 46,883 to 12. Primary kept all 12 contiguous
  mentions and missed four separated forms. For `变速箱`, matches fell
  from 15,633 to 12.
- **Keep search for broader recall.** The optimized default returned
  identical full candidate IDs and rankings to phase 1 at every scale.
  Median query latency changed little. At 10,000 rows, the median increase
  in process peak RSS across first use fell from 81.4 to 56.0 MiB.
  The 10,000-row search P99 increased from 293 to 512 μs. There was no
  consistent tail improvement in compatibility mode.
- **Compare other parsers against the target metric.** The width-two ngram
  index had the highest nDCG@10 (0.846 at one million rows), built in
  6.77 s versus 18.04 s for primary, and missed all four single-character
  queries. Both unigram configurations achieved 100% full recall.
  The width-one ngram query for `SKF-6308` hit every document, partly because
  every document has a numeric serial number. This drove high tail latency.
- **Mixed codes still need an exact lookup when identity matters.**
  Both Jieba policies matched 31,250 documents for `SKF-6308` and for
  `粤B12345` at one million rows. Shared tokens still match through OR.
  The median benefits depend on the query mix. For primary, 22 of 32
  queries returned at most 16 candidates, while the P95 stayed at 7.30 ms.

For the expanded 40-query workload and online rebuild measurements, see the
[Jieba dictionary benchmark](jieba-dictionary-benchmark.md).

## Workload and relevance judgments

The benchmark compares [Jieba query modes](fulltext-search.md#jieba-chinese-segmentation)
with mixed and ngram indexes of width one and two. The baseline uses the
phase-one binary from commit `354536e7`. The compatibility run uses the
optimized binary with unchanged DDL. The primary run changes only the Jieba query
mode. All queries use natural-language BM25. Search expansion during
tokenization is separate from SQL `WITH QUERY EXPANSION`.

The Python driver generates a deterministic, synthetic corpus. Each of the
32 topics has eight standalone mentions (grade 3), four in running text
(grade 2) and four related or separated forms (grade 1). The remaining
documents use two hard-negative templates per topic (grade 0). Shuffling
assigns primary keys after labeling. Every document ends with a unique
serial number. The default seed is 407. The topics include industrial
compounds, institutions and place names, technical terms, combinations,
mixed codes and single characters. These judgments measure the stated
template preferences. They do not estimate production relevance.

The 512 positive documents are fixed across scales. Adding rows increases
the frequency of shared substrings and the number of distractors. Repeated
templates and serial numbers affect document frequency, ties and vocabulary
size, particularly for character grams. No tokenizer determines a label.

## Method

Each trial uses a new process and a temporary persistent database. The
Rust worker executes SQL through `StorageQueryEngine` with
`utf8mb4_0900_ai_ci`. A first `FT_TOKENS` call measures cold parser cost
separately. Inserts use batches of 500 rows before creating the FULLTEXT
index with `NO_PARALLEL`. Index size is the length of its `.idx` file
after checkpoint, excluding heap, WAL and shared statistics. After
`ANALYZE TABLE`, the worker records the full matching set and a ranked
list and checks every timed run against that list.

```sql
SELECT id, MATCH(body) AGAINST('变速箱') AS score
FROM docs WHERE MATCH(body) AGAINST('变速箱')
ORDER BY score DESC, id LIMIT 10;
```

The driver shuffles parser order per trial. The worker warms the ranked
queries twice and rotates the first query each round. Timings include SQL
execution and result materialization. They exclude network transport,
generation, relevance scoring and JSON output. After searches it adds a
fixed prefix to up to 1,000 rows with one UPDATE and deletes those same rows
with one DELETE. Both statements include index maintenance.

- Precision@10 divides relevant results by ten, including empty slots.
  Recall@10 divides them by 16, so its maximum is 62.5%.
- nDCG@10 uses gain `2^grade - 1` and logarithmic rank discount.
- Full precision and recall use all matches. A query with no matches scores
  zero on both. All quality numbers are unweighted means over queries.
- Latencies are nearest-rank quantiles pooled across measured requests.
  Build, write, first-call and file-size summaries use trial medians.
  RSS readings are process high-water marks and include the runtime.

## Results

The test machine used an Apple M4, 32 GiB RAM, macOS 26.5.1 and Rust 1.95.0.
Both revisions used the same worker source and Cargo release profile. The
optimized engine is commit `6514a76a`. The runner clears inherited `WB_*`
variables and sets a parallel degree of one and token length limits of 3 to
84. Each link below includes per-query samples, result hashes and top IDs.
Large-scale measurements are single trials. Tail latency is sensitive to
local scheduling and the mix of query types.

### 1,000,000 documents

[1 trial per variant, 10 rounds per query](chinese-search-1000000.json).

| Parser | P@10 | R@10 | nDCG@10 | Full precision | Full recall | Mean hits |
|---|---:|---:|---:|---:|---:|---:|
| Jieba, phase 1 | 98.1% | 61.3% | 0.736 | 12.549% | 96.9% | 28813.5 |
| Jieba, search | 98.1% | 61.3% | 0.736 | 12.549% | 96.9% | 28813.5 |
| Jieba, primary | 98.1% | 61.3% | 0.736 | 68.767% | 83.6% | 10263.5 |
| mixed (1) | 98.1% | 61.3% | 0.479 | 12.524% | 100.0% | 70590.1 |
| mixed (2) | 83.8% | 52.3% | 0.786 | 0.045% | 87.5% | 29789.5 |
| ngram (1) | 95.0% | 59.4% | 0.466 | 12.520% | 100.0% | 146129.8 |
| ngram (2) | 84.7% | 52.9% | 0.846 | 0.040% | 87.5% | 42650.1 |

| Parser | P50 μs | P95 μs | P99 μs | First call ms | Build ms | Index MiB | Update ms | Delete ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Jieba, phase 1 | 4723.4 | 9616.4 | 10958.6 | 68.66 | 18385 | 348.09 | 64 | 32 |
| Jieba, search | 4686.5 | 9531.8 | 10795.5 | 61.24 | 18033 | 348.09 | 64 | 33 |
| Jieba, primary | 112.5 | 7303.3 | 9549.7 | 61.50 | 18036 | 348.09 | 65 | 33 |
| mixed (1) | 13209.0 | 35158.3 | 44198.2 | 0.82 | 16912 | 377.19 | 77 | 34 |
| mixed (2) | 4675.7 | 11028.5 | 12715.0 | 0.86 | 17694 | 378.16 | 59 | 30 |
| ngram (1) | 12705.5 | 812160.2 | 844237.6 | 1.36 | 6663 | 487.47 | 108 | 30 |
| ngram (2) | 4764.4 | 29354.1 | 41962.5 | 1.00 | 6769 | 510.28 | 139 | 29 |

#### Search → primary by topic

| Topic | P@10 | nDCG@10 | Full precision | Full recall | P50 μs |
|---|---:|---:|---:|---:|---:|
| 单字 | 100.0% → 100.0% | 0.865 → 0.865 | 100.000% → 100.000% | 75.0% → 75.0% | 107 → 103 |
| 地名机构 | 100.0% → 100.0% | 0.869 → 0.869 | 0.054% → 100.000% | 100.0% → 75.0% | 4837 → 109 |
| 工业词 | 100.0% → 100.0% | 0.797 → 0.797 | 0.074% → 83.342% | 100.0% → 79.2% | 2451 → 110 |
| 技术词 | 100.0% → 100.0% | 0.834 → 0.834 | 0.051% → 100.000% | 100.0% → 79.2% | 4755 → 109 |
| 混合编码 | 85.0% → 85.0% | 0.393 → 0.393 | 0.047% → 0.051% | 100.0% → 100.0% | 3955 → 3865 |
| 组合词 | 100.0% → 100.0% | 0.584 → 0.584 | 0.048% → 16.712% | 100.0% → 95.8% | 7276 → 4613 |


### 100,000 documents

[1 trial per variant, 10 rounds per query](chinese-search-100000.json).

| Parser | P@10 | R@10 | nDCG@10 | Full precision | Full recall | Mean hits |
|---|---:|---:|---:|---:|---:|---:|
| Jieba, phase 1 | 98.1% | 61.3% | 0.728 | 12.984% | 96.9% | 2885.8 |
| Jieba, search | 98.1% | 61.3% | 0.728 | 12.984% | 96.9% | 2885.8 |
| Jieba, primary | 98.1% | 61.3% | 0.728 | 68.915% | 83.6% | 1035.0 |
| mixed (1) | 98.1% | 61.3% | 0.474 | 12.745% | 100.0% | 7055.5 |
| mixed (2) | 83.8% | 52.3% | 0.790 | 0.452% | 87.5% | 2982.9 |
| ngram (1) | 95.9% | 60.0% | 0.458 | 12.699% | 100.0% | 14392.1 |
| ngram (2) | 87.5% | 54.7% | 0.865 | 0.405% | 87.5% | 4097.8 |

| Parser | P50 μs | P95 μs | P99 μs | First call ms | Build ms | Index MiB | Update ms | Delete ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Jieba, phase 1 | 559.1 | 988.6 | 1105.5 | 66.28 | 1634 | 34.84 | 55 | 29 |
| Jieba, search | 549.6 | 963.6 | 1081.6 | 61.31 | 1585 | 34.84 | 52 | 29 |
| Jieba, primary | 97.0 | 734.8 | 817.1 | 61.92 | 1586 | 34.84 | 53 | 29 |
| mixed (1) | 1312.7 | 3178.9 | 3943.2 | 1.57 | 1543 | 37.75 | 67 | 32 |
| mixed (2) | 608.5 | 948.7 | 1274.9 | 1.09 | 1550 | 37.86 | 52 | 28 |
| ngram (1) | 1432.4 | 21305.3 | 23931.1 | 1.12 | 693 | 47.73 | 92 | 29 |
| ngram (2) | 626.9 | 2525.4 | 3640.4 | 1.35 | 685 | 50.91 | 108 | 28 |

### 10,000 documents

[3 trials per variant, 20 rounds per query](chinese-search-10000.json).

| Parser | P@10 | R@10 | nDCG@10 | Full precision | Full recall | Mean hits |
|---|---:|---:|---:|---:|---:|---:|
| Jieba, phase 1 | 98.1% | 61.3% | 0.722 | 17.245% | 96.9% | 293.1 |
| Jieba, search | 98.1% | 61.3% | 0.722 | 17.245% | 96.9% | 293.1 |
| Jieba, primary | 98.1% | 61.3% | 0.722 | 70.378% | 83.6% | 112.0 |
| mixed (1) | 98.4% | 61.5% | 0.457 | 14.934% | 100.0% | 707.2 |
| mixed (2) | 84.4% | 52.7% | 0.792 | 4.438% | 87.5% | 302.3 |
| ngram (1) | 97.5% | 60.9% | 0.450 | 14.481% | 100.0% | 1412.2 |
| ngram (2) | 87.2% | 54.5% | 0.856 | 3.990% | 87.5% | 395.6 |

| Parser | P50 μs | P95 μs | P99 μs | First call ms | Build ms | Index MiB | Update ms | Delete ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Jieba, phase 1 | 178.1 | 255.1 | 292.8 | 69.69 | 172 | 3.50 | 40 | 27 |
| Jieba, search | 177.9 | 270.0 | 512.4 | 69.38 | 169 | 3.50 | 40 | 27 |
| Jieba, primary | 99.4 | 185.2 | 196.2 | 62.63 | 167 | 3.50 | 40 | 27 |
| mixed (1) | 287.0 | 456.1 | 494.5 | 1.48 | 153 | 3.80 | 55 | 32 |
| mixed (2) | 196.3 | 289.0 | 368.0 | 1.62 | 166 | 3.81 | 44 | 28 |
| ngram (1) | 324.0 | 1979.5 | 2359.0 | 2.21 | 87 | 4.67 | 71 | 29 |
| ngram (2) | 197.8 | 464.0 | 521.7 | 1.42 | 88 | 4.94 | 67 | 27 |

## Reproduction

Build the same worker with the two revisions from the repository root.
The benchmark requires Python 3.12 or newer and the repository Rust toolchain.

```sh
base=$(mktemp -d)
git archive 354536e7 | tar -xf - -C "$base"
cp examples/chinese_search_bench.rs "$base/examples/"
cargo build --manifest-path "$base/Cargo.toml" --locked --release --example chinese_search_bench
cargo build --locked --release --example chinese_search_bench
python3 scripts/chinese_search_bench.py \
  --baseline "$base/target/release/examples/chinese_search_bench" \
  --worker target/release/examples/chinese_search_bench \
  --rows 10000 --rounds 20 --trials 3 --output /tmp/chinese-search.json
python3 scripts/test_chinese_search_bench.py
```

For the two larger runs use `--rows 100000` or `--rows 1000000` with
`--rounds 10 --trials 1`, and a separate output path for each run.
Use `--modes` to select a subset. Omitting `--baseline` runs the current
binary only. The JSON output records the input and binary hashes, query
metrics, top IDs, raw samples and per-trial resource measurements.
