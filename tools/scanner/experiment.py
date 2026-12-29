"""Phase B development replay. No supplied corners or card IDs enter recognition."""

import json
from time import perf_counter

import cv2

import assets
import benchmark
from recognition import Scanner


def main():
    rows = assets.read_frames()
    scanner = Scanner()
    frames = []
    modes = ("single", "single_stamp", "rolling", "rolling_stamp")
    for _, clip in benchmark.clips(rows):
        scanner.history.clear()
        for row in clip:
            path = row["img_path"]
            image = cv2.imread(str(assets.FRAMES / path))
            start = perf_counter()
            observation = scanner.observe(image)
            rankings = scanner.rank(observation)
            elapsed = (perf_counter() - start) * 1000
            key = row["card_id"]
            frame = {
                "frame": path,
                "expected": key,
                "ms": elapsed,
                "stamp": observation.stamp if observation else None,
            }
            for mode in modes:
                hits = rankings.get(mode, [])
                frame[mode] = {"hits": hits, **benchmark.score(key, hits, scanner.cards)}
            frames.append(frame)
    out = assets.DATA / "results"
    out.mkdir(exist_ok=True)
    (out / "phase-b.jsonl").write_text("".join(json.dumps(f) + "\n" for f in frames))
    for mode in modes:
        counts = {k: sum(f[mode][k] for f in frames) for k in ("card", "exact", "top5")}
        print(mode, counts, "/", len(frames))


if __name__ == "__main__":
    main()
