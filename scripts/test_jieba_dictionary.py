import unittest

import chinese_search_bench as bench
import jieba_dictionary as jd


class DictionaryTests(unittest.TestCase):
    def test_pin_is_stable_for_equivalent_files(self):
        first = jd.canonical(["# header", "电机过热 0 n", "", "智能装配单元"])
        self.assertEqual(first, jd.canonical(["智能装配单元 100000", "电机过热 0"]))
        self.assertEqual(jd.version("industrial", first),
                         "f2888225b4797f439e3066d52ca090380259c65bb743d4c918c47f3bcf2f970c")
        self.assertNotEqual(jd.version("default", first), jd.version("industrial", first))
        self.assertIn("798c3e844d67f94a597be4665d8c62c9089f0bf6dcbd03cdd7aaef42284b1f87",
                      jd.statement("test.t", "ft", "industrial"))

    def test_identifier_quoting_and_restore(self):
        digest = "F" * 64
        ddl = jd.statement("schema.t", "a`b", "default", restore=digest)
        self.assertIn("`schema`.`t` ALTER INDEX `a``b`", ddl)
        self.assertIn("dictionary_version='" + digest.lower() + "'", ddl)
        self.assertIn("LOCK=NONE", ddl)
        for table in ["a.b.c", ".t", "x\ny", "x"*65]:
            with self.assertRaises(ValueError):
                jd.statement(table, "ft", "default")
        with self.assertRaises(ValueError):
            jd.statement("t", "ft", "default", restore="typo")

    def test_reject_invalid_or_unbounded_files(self):
        for lines in [[], ["foo"], ["词 -1"], ["词 1.0"], ["词 1000001"], ["词 1 n extra"],
                      ["词", "词 2"], ["词" * 65], ["词':1"], ["词 1", "词 0"],
                      [chr(0x4e00+i) for i in range(257)],
                      [chr(0x4e00+i) + "词" * 32 for i in range(100)]]:
            with self.assertRaises(ValueError):
                jd.canonical(lines)

    def test_labeled_domain_corpus(self):
        topics = bench.TOPICS + bench.DOMAIN_TOPICS
        docs, labels = bench.corpus(5000, 407, topics)
        self.assertEqual(len(labels), 40)
        self.assertEqual(len(docs), 5000)
        self.assertTrue(all(len(q) == 16 for q in labels))
        for i, (_, query, *_) in enumerate(topics):
            self.assertFalse(any(query in d and j not in labels[i]
                                     for j, d in enumerate(docs, 1)), query)


if __name__ == "__main__":
    unittest.main()
