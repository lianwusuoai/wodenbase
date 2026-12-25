import unittest

import chinese_search_bench as bench


class ChineseSearchBenchmarkTests(unittest.TestCase):
    def test_seed_and_relevance_are_independent_of_tokenization(self):
        docs, labels = bench.corpus(10000, 407)
        self.assertEqual((docs, labels), bench.corpus(10000, 407))
        self.assertNotEqual(docs, bench.corpus(10000, 408)[0])
        self.assertEqual(len(set(docs)), len(docs))
        for (_, query, *_), relevant in zip(bench.TOPICS, labels, strict=True):
            self.assertEqual(sorted(relevant.values()), [1] * 4 + [2] * 4 + [3] * 8)
            self.assertFalse(any(query in doc and i not in relevant
                                 for i, doc in enumerate(docs, 1)), query)
        with self.assertRaises(ValueError):
            bench.corpus(575, 407)

    def test_ranking_and_full_match_metrics(self):
        grades = {1: 3, 2: 1}
        best = bench.metrics([1, 2, 3], [3, 2, 1], grades)
        self.assertEqual(best["p10"], 0.2)
        self.assertEqual(best["r10"], 1.0)
        self.assertEqual(best["ndcg10"], 1.0)
        self.assertAlmostEqual(best["precision"], 2 / 3)
        self.assertLess(bench.metrics([2, 1], [1, 2], grades)["ndcg10"], 1)
        self.assertEqual(bench.metrics([1], [1], grades)["recall"], 0.5)
        self.assertFalse(any(bench.metrics([], [], grades).values()))
        for top, all_ids in [([1, 1], [1, 2]), ([1], [2]), ([1, 2], [1, 1]), ([], [1])]:
            with self.assertRaises(ValueError):
                bench.metrics(top, all_ids, grades)

    def test_pooled_nearest_rank(self):
        self.assertEqual(bench.percentiles(list(range(100, 0, -1))),
                         dict(p50_us=50, p95_us=95, p99_us=99))

    def test_trial_drift_is_rejected(self):
        with self.assertRaises(ValueError):
            bench.summarize([dict(top=[[1]], matches=[[1]]),
                             dict(top=[[2]], matches=[[2]])], [{1: 3}])


if __name__ == "__main__":
    unittest.main()
