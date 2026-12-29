import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock

import numpy as np

import alignment
import pilot
import recognition

CARDS = {
    "original": ("card", "C18", "222a", True),
    "list": ("card", "PLST", "C18-222a", True),
    "different": ("card", "PLST", "C18-222", True),
}


class RecognitionTests(unittest.TestCase):
    def test_skewed_vertices_are_unique_and_ordered(self):
        points = np.float32([[520, 460], [900, 560], [680, 1060], [250, 900]])
        np.testing.assert_array_equal(alignment.upright(points[[2, 0, 3, 1]]), points)
        self.assertIsNone(alignment.upright(points[[0, 0, 2, 3]]))

    def test_footer_requires_contrast(self):
        crop = np.zeros((880, 630, 3), np.uint8)
        self.assertIsNone(recognition.stamp(crop))
        crop[-60:-30, 45:55] = 200
        self.assertIs(recognition.stamp(crop), False)
        crop[-45:-33, 18:30] = 200
        self.assertIs(recognition.stamp(crop), True)

    def test_stamp_only_swaps_matching_reprint(self):
        hits = [("original", 0.95), ("different", 0.94), ("list", 0.93)]
        self.assertEqual(recognition.verify(hits, CARDS, None), hits)
        self.assertEqual(recognition.verify(hits[:2], CARDS, True), hits[:2])
        listed = recognition.verify(hits, CARDS, True)
        self.assertEqual(listed[0], ("list", 0.93))
        self.assertEqual(recognition.verify(listed, CARDS, False)[0], hits[0])


class PilotTests(unittest.TestCase):
    def test_hold_occlusion_gap_and_fast_swap(self):
        scanner = Mock()
        scanner.rank.return_value = {}
        tracker = pilot.Tracker(scanner)
        a = recognition.Observation(np.array([1.0, 0.0]), None, 100.0)
        b = recognition.Observation(np.array([0.0, 1.0]), None, 100.0)
        tracks = [
            tracker.step(t, x)["track"] for t, x in enumerate([a, a, None, a, None, None, a, b, b])
        ]
        self.assertEqual(tracks, [1, 1, None, 1, None, None, 2, 3, 3])

    def test_proposals_require_repeat_and_review_ambiguity(self):
        frames = [
            {"seconds": i, "track": 1, "sharpness": 5, "rolling_stamp": [("a", 0.9), ("b", 0.89)]}
            for i in range(5)
        ]
        self.assertEqual(list(pilot.proposals(frames[:1])), [])
        self.assertEqual([p["status"] for p in pilot.proposals(frames)], ["review"])

    def test_labels_and_independent_copy_counts(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "labels.csv"
            path.write_text("start,end,copy,set,number\n0,2,X,c18,222a\n2,4,Y,c18,222a\n")
            labels = pilot.read_labels(path, CARDS)
            guesses = [
                {"time": t, "id": "original", "candidates": [("original", 0.9)]}
                for t in (1, 1.5, 5)
            ]
            counts = pilot.evaluate(labels, guesses)
            self.assertEqual((counts["exact"], counts["missed"], counts["extra"]), (1, 1, 2))
            path.write_text(path.read_text() + "3,6,Z,c18,222a\n")
            with self.assertRaises(ValueError):
                pilot.read_labels(path, CARDS)
