"""Check the scoring rules independently of the current CLI build."""

import unittest

from quality import SOURCES, TASKS, Query, score, summarize


def result(query, **fields):
    return dict(score(query, dict(truncated=False, **fields)), bytes=50, ms=1.5)


class QualityTests(unittest.TestCase):
    def test_micro_counts_and_rank_before_deduplication(self):
        hit = {"path": "a.ts", "line": 1, "name": "save"}
        extra = dict(hit, line=2)
        late = dict(hit, line=3)
        rows = [
            result(
                Query("callers save", ("a.ts:1:save", "a.ts:3:save"), ("a.ts:2:save",)),
                items=[hit] * 9 + [extra, late],
            ),
            result(Query("callers load", ("b.ts:1:load",)), items=[]),
        ]
        totals = summarize(rows)
        self.assertEqual(totals["precision"], 0.6667)
        self.assertEqual(totals["recall"], 0.6667)
        self.assertEqual(totals["recall@10"], 0.3333)
        self.assertEqual(totals["negative_hits"], 1)
        self.assertIsNone(totals["unknown_rate"])
        self.assertEqual(
            (totals["queries"], totals["bytes"], totals["ms"]), (2, 100, 3)
        )

    def test_unknowns_and_empty_responses(self):
        unknown = {"evidence": "unknown", "chain": [], "kind": "unresolved"}
        event = {
            "evidence": "inferred",
            "kind": "db.write",
            "chain": [{"path": "app.ts", "line": 2}, {"path": "db.ts", "line": 4}],
        }
        rows = [
            result(
                Query("effects save", ("db.ts:4:db.write",)), effects=[unknown, event]
            ),
            result(Query("effects preview"), effects=[]),
        ]
        totals = summarize(rows)
        self.assertEqual(totals["unknown_rate"], 0.5)
        self.assertEqual(totals["precision"], 1)
        self.assertEqual(totals["recall"], 1)
        empty = summarize(rows[1:])
        self.assertIsNone(empty["precision"])
        self.assertIsNone(empty["recall"])

    def test_labels_exist_and_are_disjoint(self):
        for queries in TASKS.values():
            for query in queries:
                labels = query.expected + query.negatives
                self.assertEqual(len(labels), len(set(labels)), query.command)
                for label in labels:
                    path, line, _ = label.split(":")
                    self.assertIn(
                        int(line), range(1, len(SOURCES[path].splitlines()) + 1)
                    )


if __name__ == "__main__":
    unittest.main()
