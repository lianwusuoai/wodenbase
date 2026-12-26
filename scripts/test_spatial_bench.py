"""Offline tests of spatial benchmark correctness, accounting and table ownership."""

import io
import struct
import unittest
from contextlib import redirect_stderr
from unittest.mock import MagicMock, patch

import spatial_bench as bench


class SpatialBenchTests(unittest.TestCase):
    def test_join_only_preserves_million_row_default_and_membership(self):
        args = bench.arguments(["--join-only"])
        self.assertEqual(args.rows, 1_000_000)
        self.assertFalse(bench.arguments([]).join_only)
        output = {}
        with patch("spatial_bench.measure", return_value=([(1,)], {})) as timed, patch(
            "spatial_bench.membership_digest", return_value="verified"
        ) as checked:
            conn = MagicMock()
            bench.read_suite([conn], None, "t", "point", "mysql", args, output)
        self.assertEqual(list(output), ["zone_join"])
        self.assertEqual(output["zone_join"]["digest"], "verified")
        self.assertEqual(timed.call_count, 1)
        self.assertIn("ST_Intersects", timed.call_args.args[2])
        self.assertIn("z.zone_id", checked.call_args.args[2])

    def test_distance_only_keeps_radius_oracle_and_ordered_ids(self):
        args = bench.arguments(["--distance-only", "--rows", "2"])
        conn, output = MagicMock(), {}
        runs = [([(2,)], {}), ([(2,)], {}), ([(2,), (1,)], {})]
        with patch("spatial_bench.measure", side_effect=runs), patch(
            "spatial_bench.membership_digest", return_value="same"
        ) as checked:
            bench.read_suite([conn], None, "t", "point", "mysql", args, output)
        self.assertEqual(list(output), ["radius_scan", "radius_box", "nearest_10"])
        self.assertEqual(checked.call_count, 2)
        self.assertEqual(output["nearest_10"]["digest"], bench.digest([(2,), (1,)]))
        with patch("spatial_bench.measure", side_effect=runs), patch(
            "spatial_bench.membership_digest", side_effect=["a", "b"]
        ), self.assertRaisesRegex(ValueError, "Bounding box"):
            bench.read_suite([conn], None, "t", "point", "mysql", args, {})

    def test_wodenbase_distance_only_checks_dwithin_membership(self):
        args = bench.arguments(["--distance-only", "--rows", "2"])
        runs = [([(1,)], {}), ([(1,)], {}), ([(2,), (1,)], {}), ([(1,)], {})]
        with patch("spatial_bench.measure", side_effect=runs) as timed, patch(
            "spatial_bench.membership_digest", side_effect=["a", "a", "b"]
        ), self.assertRaisesRegex(ValueError, "dwithin disagrees"):
            bench.read_suite([MagicMock()], None, "t", "point", "wodenbase", args, {})
        self.assertIn("ST_DWithin", timed.call_args_list[3].args[2])

    def test_postgis_distance_alternatives_must_match_portable_sql(self):
        args = bench.arguments(["--distance-only", "--rows", "2"])
        runs = [([(2,)], {}), ([(2,)], {}), ([(2,), (1,)], {}), ([(2,)], {}), ([(1,), (2,)], {})]
        with patch("spatial_bench.measure", side_effect=runs) as timed, patch(
            "spatial_bench.membership_digest", return_value="same"
        ), self.assertRaisesRegex(ValueError, "pg_knn disagrees"):
            bench.read_suite([MagicMock()], None, "t", "point", "pg", args, {})
        self.assertIn("ST_DWithin", timed.call_args_list[3].args[2])
        self.assertIn("<->", timed.call_args_list[4].args[2])

    def test_seed_batch_independence_and_polygon_closure(self):
        args = bench.arguments(["--rows", "30", "--vertices", "3"])
        rows = list(bench.rows("polygon", args))
        args.batch = 1
        self.assertEqual(rows, list(bench.rows("polygon", args)))
        self.assertEqual(len(rows), 33)
        self.assertEqual(rows[0][1], "POLYGON((5000 5000,5008 5000,5004 5025,5000 5000))")
        self.assertEqual(rows[0][2][:13], struct.pack("<BIII", 1, 3, 1, 4))
        self.assertEqual(rows[0][2][13:29], rows[0][2][-16:])
        args.seed += 1
        self.assertNotEqual(rows, list(bench.rows("polygon", args)))

    def test_all_spatial_types_and_nested_wkb(self):
        self.assertEqual(bench.arguments([]).kinds, [
            "point", "linestring", "polygon", "multipoint", "multilinestring",
            "multipolygon", "geometrycollection", "geometry",
        ])
        for code, children in enumerate((
            ("point", "point"), ("linestring", "linestring"), ("polygon", "polygon"),
            ("point", "linestring", "polygon"),
        ), start=4):
            kind = bench.CONCRETE[code - 1]
            wkt, binary = bench.shape(kind, 2, 5, 3)
            expected = struct.pack("<BII", 1, code, len(children))
            for i, child in enumerate(children):
                expected += bench.shape(child, 2, 5 + 40 * i, 3)[1]
            self.assertEqual(binary, expected)
            self.assertTrue(wkt.startswith(kind.upper() + "("))
        for x, kind in enumerate(bench.CONCRETE):
            self.assertEqual(bench.shape("geometry", x, 0, 3), bench.shape(kind, x, 0, 3))
        with self.assertRaises(ValueError):
            bench.shape("unknown", 0, 0, 3)

    def test_equality_uses_actual_shape_and_vertex_count(self):
        for kind in ("multipoint", "geometrycollection", "geometry"):
            queries = {name: q for name, q, _ in bench.cases("t", kind, False, 5)}
            self.assertEqual(len(queries), 13)
            self.assertIn(bench.shape(kind, 5000, 5000, 5)[0], queries["equals"])

    def test_mutation_size_preserves_initial_data(self):
        default = bench.arguments(["--rows", "30"])
        small = bench.arguments(["--rows", "30", "--mutation-rows", "1"])
        self.assertEqual(default.mutation_rows, 3)
        self.assertEqual(bench.arguments(["--rows", "1"]).mutation_rows, 1)
        expected = list(bench.rows("geometry", default))
        self.assertEqual(list(bench.rows("geometry", small)), expected[:31])

    def test_invalid_options(self):
        for flags in (
            ["--rows", "0"],
            ["--join-only", "--distance-only"],
            ["--mutation-rows", "0"],
            ["--rows", "2", "--mutation-rows", "3"],
            ["--clients", "-1"],
            ["--engines", "pg", "pg"],
            ["--vertices", "2"],
            ["--repeat", "0"],
        ):
            with self.subTest(flags=flags), redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                bench.arguments(flags)

    def test_summary_ratios_follow_engine_names_and_require_pass(self):
        def server(size):
            return {"tables": {"point": {"storage": {"indexed": {"total_bytes": size}}}}}

        report = {
            "settings": vars(bench.arguments(["--kinds", "point"])),
            "servers": {"mysql": server(200), "wodenbase": server(100), "pg": server(50)},
            "errors": [],
            "warnings": [],
            "started": "",
            "revision": "",
            "python": "",
            "platform": "",
            "status": "PASS",
        }
        self.assertIn("0.50× | 2.00×", bench.markdown(report))
        report["status"] = "FAIL"
        self.assertNotIn("0.50×", bench.markdown(report))

    @patch("spatial_bench.query")
    def test_concurrent_warmup_failure_releases_peers(self, query):
        def read(conn, sql):
            if conn == "bad":
                raise ValueError("warmup failed")
            return [(1,)]

        query.side_effect = read
        with bench.ThreadPoolExecutor(2) as pool, self.assertRaisesRegex(ValueError, "warmup failed"):
            bench.measure(["ok", "bad"], pool, "sql", bench.arguments(["--clients", "2"]))

    def test_membership_is_order_independent_and_checks_identity_and_multiplicity(self):
        def signature(records, count=2):
            conn = MagicMock()
            conn.cursor.return_value.__enter__.return_value.stream.return_value = records
            return bench.membership_digest(conn, True, "sql", count, 4)

        a = signature([(1,), (4,)])
        self.assertEqual(a, signature([(4,), (1,)]))
        self.assertNotEqual(a, signature([(2,), (3,)]))
        self.assertNotEqual(signature([(1, 1), (2, 2)]), signature([(1, 2), (2, 1)]))
        for invalid in ([(1,)], [(1,), (1,)], [(0,), (1,)], [(4,), (5,)]):
            with self.assertRaises(ValueError):
                signature(invalid)
        self.assertNotEqual(bench.digest([(1,), (2,)]), bench.digest([(2,), (1,)]))
        self.assertNotEqual(bench.digest([(1, b"a")]), bench.digest([(1, b"b")]))

    def test_detects_cross_engine_and_indexed_result_changes(self):
        def server(base, indexed):
            reads = {
                stage: {"bbox": {"digest": value}} for stage, value in (("base", base), ("indexed", indexed))
            }
            return {"tables": {"point": {"reads": reads}}}

        report = {
            "settings": {"kinds": ["point"]},
            "servers": {"mysql": server("a", "a"), "pg": server("a", "a")},
        }
        self.assertEqual(bench.compare(report), [])
        report["servers"]["pg"] = server("a", "b")
        self.assertEqual(len(bench.compare(report)), 1)
        report["servers"]["pg"] = server("b", "b")
        self.assertEqual(len(bench.compare(report)), 2)

    @patch("spatial_bench.query")
    def test_mysql_does_not_treat_missing_rtree_stats_as_zero_cost(self, query):
        query.side_effect = [[(16384, 0)], [(131072, 114688)]]
        size = bench.storage(None, "mysql", "t", 2, 42)
        self.assertEqual(size["catalog_bytes"], 16384)
        self.assertEqual(size["total_bytes"], 131072)
        self.assertEqual(size["bytes_per_row"], 65536)
        query.side_effect = [[(16384, 0)], []]
        unknown = bench.storage(None, "mysql", "t", 2, 42)
        self.assertIsNone(unknown["total_bytes"])
        self.assertIn("warning", unknown)

    @patch("spatial_bench.query")
    def test_only_drop_after_successful_create(self, query):
        args = bench.arguments([])
        query.side_effect = RuntimeError("collision")
        with self.assertRaisesRegex(RuntimeError, "collision"):
            bench.run_kind("pg", [None], None, "point", args, {"table": "t"})
        self.assertEqual(query.call_count, 1)
        query.side_effect = [(), RuntimeError("load failed"), ()]
        with self.assertRaisesRegex(RuntimeError, "load failed"):
            bench.run_kind("pg", [None], None, "point", args, {"table": "t"})
        query.assert_called_with(None, "DROP TABLE t")

    @patch("spatial_bench.time.perf_counter", side_effect=[0, 0, 0.001, 0.001, 0.004, 0.004])
    @patch("spatial_bench.query", side_effect=[[(0,)], [(2,)], [(2,)]])
    def test_latency_excludes_warmup(self, query, clock):
        result, metrics = bench.measure([None], None, "sql", bench.arguments(["--repeat", "2"]))
        self.assertEqual(result, [(2,)])
        self.assertEqual(metrics["p50_ms"], 2)
        self.assertEqual(metrics["p95_ms"], 3)
        self.assertEqual(metrics["qps"], 500)
