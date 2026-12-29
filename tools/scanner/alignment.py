"""Phase B geometry for a single upright card. All coordinates here are pixels."""

import cv2
import numpy as np
import onnxruntime as ort
from collector_vision import weights
from collector_vision.detectors.neural import _preprocess

from benchmark import SHARPNESS

WIDTH, HEIGHT = 630, 880


def upright(points):
    # Ordering vertices independently by x+y and x-y can reuse a vertex under skew.
    hull = cv2.convexHull(np.asarray(points, np.float32)).reshape(-1, 2)
    if len(hull) != 4 or cv2.contourArea(hull) < 10000:
        return None
    top = np.argmin(hull[:, 1] + np.roll(hull[:, 1], -1))
    return np.roll(hull, -top, axis=0)


class Detector:
    def __init__(self):
        # Read the four distinct predictions before CollectorVision orders them.
        options = ort.SessionOptions()
        options.intra_op_num_threads = 4
        self.model = ort.InferenceSession(
            str(weights.CORNER_DETECTOR), options, providers=["CPUExecutionProvider"]
        )

    def detect(self, image):
        corners, sharpness = self.model.run(
            ["corners", "sharpness"], {"image": _preprocess(image, 384)}
        )
        if sharpness.item() < SHARPNESS:
            return None
        return upright(corners.reshape(4, 2).clip(0, 1) * image.shape[1::-1])


def straighten(image, points):
    target = np.float32([[0, 0], [WIDTH - 1, 0], [WIDTH - 1, HEIGHT - 1], [0, HEIGHT - 1]])
    return cv2.warpPerspective(image, cv2.getPerspectiveTransform(points, target), (WIDTH, HEIGHT))
