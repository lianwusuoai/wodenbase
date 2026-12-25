import unittest

from jieba_rebuild_bench import summarize


def trial(peak, count):
    return dict(rows=10000, reopen_verified=True, committed_inserts=count,
                captured_entries=4 * count, replayed_rows=4 * count,
                insert_p50_us=200, insert_p95_us=300, insert_p99_us=400,
                insert_p999_us=600, insert_max_us=peak, read_p99_us=500,
                rebuild_ms=100, publish_us=500,
                over_5ms=1, over_10ms=1, over_50ms=int(peak > 50000),
                over_100ms=int(peak > 100000),
                slowest=[dict(id=10002, start_us=3100, insert_us=peak)])


class RebuildBenchmarkTests(unittest.TestCase):
    def test_median_of_maxima_and_total_slow_writes(self):
        runs = [trial(450000, 2000), trial(12000, 1000), trial(50000, 1200)]
        result = summarize(10000, runs)
        self.assertEqual(result["median"]["insert_max_us"], 50000)
        self.assertEqual(result["total"]["over_50ms"], 1)
        self.assertEqual(result["total"]["committed_inserts"], 4200)
        self.assertEqual(result["trials"][0]["worst_start_us"], 3100)
        self.assertIn("slowest", runs[0])

    def test_incomplete_or_inconsistent_trial_is_rejected(self):
        for change in [dict(reopen_verified=False), dict(replayed_rows=0),
                       dict(committed_inserts=0), dict(rows=100000),
                       dict(insert_max_us=42)]:
            with self.assertRaises(ValueError):
                summarize(10000, [dict(trial(12000, 1000), **change)])


if __name__ == "__main__":
    unittest.main()
