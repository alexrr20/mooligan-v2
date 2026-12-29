"""Experimental single-card recognition. No camera, labels or collection writes."""

from collections import Counter, deque
from dataclasses import dataclass

import collector_vision as cv
import cv2
import numpy as np
from collector_vision import weights

import alignment
import assets
import benchmark


def stamp(crop):
    """Look for a small, isolated light mark beside a readable dark footer."""
    footer = cv2.cvtColor(crop[-90:, :100], cv2.COLOR_BGR2GRAY)
    black = float(np.median(footer[30:68, 10:30]))
    white = float(np.percentile(footer[30:68, 40:], 97))
    if black > 85 or white - black < 50:
        return None
    mask = (footer > black + (white - black) * 0.6).astype(np.uint8)
    _, _, stats, centers = cv2.connectedComponentsWithStats(mask)
    for (_, _, w, h, area), (x, y) in zip(stats[1:], centers[1:]):
        if 14 <= x <= 32 and 34 <= y <= 63 and 9 <= w <= 21 and 7 <= h <= 24 and area >= 58:
            return True
    if mask[34:62, 14:31].sum() <= 4:
        return False
    return None


def verify(hits, cards, evidence):
    """Only reorder a catalog-confirmed original/The List pair already in the shortlist."""
    if not hits or evidence is None:
        return hits
    first = cards.get(hits[0][0])
    if not first or not first[0] or (first[1] == "PLST") == evidence:
        return hits
    for i, (key, _) in enumerate(hits[1:], 1):
        other = cards.get(key)
        if not other or other[0] != first[0]:
            continue
        listed, original = (other, first) if evidence else (first, other)
        if listed[1] == "PLST" and listed[2] == f"{original[1]}-{original[2]}":
            return [hits[i], *hits[:i], *hits[i + 1 :]]
    return hits


@dataclass
class Observation:
    vector: np.ndarray
    stamp: bool | None
    sharpness: float


class Scanner:
    def __init__(self):
        self.source, self.cards = benchmark.paper_catalog()
        self.index = assets.load_index()
        if not self.index.embedding_model.endswith(benchmark.sha(weights.EMBEDDER)):
            raise ValueError("Reference index requires different embedder weights")
        self.detector = alignment.Detector()
        self.embedder = cv.NeuralEmbedder(provider="cpu", num_threads=4)
        self.history = deque(maxlen=benchmark.WINDOW)

    def observe(self, image):
        points = self.detector.detect(image)
        if points is None:
            return None
        crop = alignment.straighten(image, points)
        sharpness = cv2.Laplacian(cv2.cvtColor(crop, cv2.COLOR_BGR2GRAY), cv2.CV_32F).var()
        # Trim about 1% at each edge for Milo only. Preserve the full footer above.
        aligned = 0.98 * points + 0.02 * points.mean(axis=0)
        corners = aligned / np.float32(image.shape[1::-1])
        vector = self.embedder.embed(cv.DetectionResult(corners).dewarp(image))
        return Observation(vector, stamp(crop), float(sharpness))

    def rank(self, observation):
        if observation is None:
            self.history.clear()
            return {}
        self.history.append(observation)
        single = benchmark.search(self.index, [observation.vector])
        rolling = benchmark.search(self.index, [item.vector for item in self.history])
        votes = Counter(item.stamp for item in self.history if item.stamp is not None)
        majority = None
        if votes[True] != votes[False]:
            majority = votes[True] > votes[False]
        return {
            "single": single,
            "single_stamp": verify(single, self.cards, observation.stamp),
            "rolling": rolling,
            "rolling_stamp": verify(rolling, self.cards, majority),
        }
