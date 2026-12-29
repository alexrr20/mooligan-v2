import unittest
from unittest.mock import Mock, patch

import numpy as np

import benchmark

CARDS = {
    "original": ("oracle", "C18", "222", True),
    "reprint": ("oracle", "PLST", "C18-222", True),
}


class BenchmarkTests(unittest.TestCase):
    def test_identity_separate_from_printing(self):
        hits = [("original", 0.97), ("reprint", 0.96)]
        self.assertEqual(
            benchmark.score("reprint", hits, CARDS), {"card": True, "exact": False, "top5": True}
        )
        self.assertFalse(benchmark.score("original", [("unknown", 0.9)], CARDS)["card"])

    def test_coverage_keeps_mismatched_labels_and_index_gaps(self):
        rows = [{"card_id": "reprint", "set_code": "mb1"}] * 2
        report = benchmark.coverage(rows, CARDS, {"original"})
        self.assertEqual(report["missing_from_index"], ["reprint"])
        self.assertEqual(
            report["set_disagreements"],
            [{"id": "reprint", "csv": "MB1", "catalog": "PLST C18-222", "frames": 2}],
        )

    def test_search_averages_vectors_and_deduplicates_faces(self):
        index = Mock()
        index.search.return_value = [(0.8, "a"), (0.7, "a"), (0.6, "b")]
        self.assertEqual(benchmark.search(index, np.eye(2)), [("a", 0.8), ("b", 0.6)])
        np.testing.assert_allclose(index.search.call_args.args[0], np.ones(2) / np.sqrt(2))

    @patch("benchmark.cv2.imread")
    def test_history_is_causal_and_resets_on_miss_and_new_video(self, _read):
        rows = [
            {"img_path": f"{clip}-{n}.jpg", "frame_number": str(n), "card_id": "original"}
            for clip, n in [("B", 0)] + [("A", i) for i in reversed(range(1, 17, 2))]
        ]
        detector, embedder, index = Mock(), Mock(), Mock()
        detector.detect.side_effect = [
            Mock(card_present=p) for p in [True] * 6 + [False, True, True]
        ]
        embedder.embed.return_value = np.ones(2)
        index.search.return_value = [(0.9, "original")]
        results = benchmark.replay(rows, detector, embedder, index, CARDS)
        self.assertEqual(results[5]["frame"], "A-11.jpg")
        self.assertEqual([r["window"] for r in results], [1, 2, 3, 4, 5, 5, 0, 1, 1])
        self.assertEqual(results[6]["rolling"]["hits"], [])
        report = benchmark.summarize(results, CARDS)
        self.assertEqual(report["missed"], 1)
        self.assertEqual(report["rolling"]["exact"], 8)
