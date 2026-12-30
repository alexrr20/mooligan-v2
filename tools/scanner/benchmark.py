"""Offline Sol Ring replay. Rank against every reference face before scoring."""

import hashlib
import json
import platform
import sqlite3
import tomllib
from collections import Counter, deque
from contextlib import closing
from itertools import groupby
from pathlib import Path
from time import perf_counter_ns

import collector_vision as cv
import cv2
import numpy as np
from collector_vision import weights

import assets

WINDOW = 5
SHARPNESS = 0.02


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def paper_catalog():
    path = assets.ROOT / "data/scrollrack.sqlite"
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        (source,) = db.execute("SELECT value FROM meta WHERE key='catalog.source_file'").fetchone()
        rows = db.execute("""
            SELECT id, oracle_id, upper(set_code), collector_number, i.normal IS NOT NULL
            FROM cards c LEFT JOIN card_images i ON i.card_id = c.id
            WHERE EXISTS (SELECT 1 FROM json_each(c.games) WHERE value = 'paper')
            ORDER BY id
        """).fetchall()
    return source, {key: (oracle, code, num, image) for key, oracle, code, num, image in rows}


def coverage(rows, cards, index_ids):
    expected = {r["card_id"] for r in rows}
    disagreements = Counter()
    for row in rows:
        key = row["card_id"]
        code = row["set_code"].upper()
        if key in cards and cards[key][1] != code:
            disagreements[(key, code)] += 1
    return {
        "expected": len(expected),
        "missing_from_paper": sorted(expected - cards.keys()),
        "missing_from_index": sorted(expected - index_ids),
        "missing_oracle_id": sorted(k for k in expected & cards.keys() if not cards[k][0]),
        "paper_printings": len(cards),
        "index_printings": len(index_ids),
        "paper_without_index": sorted(cards.keys() - index_ids),
        "index_without_paper": sorted(index_ids - cards.keys()),
        "paper_without_image_url": sorted(k for k, v in cards.items() if not v[3]),
        "set_disagreements": [
            {"id": k, "csv": code, "catalog": " ".join(cards[k][1:3]), "frames": n}
            for (k, code), n in disagreements.items()
        ],
    }


def clips(rows):
    # The filename ends in .mp4-<frame>.jpg. A printing may have several videos.
    def video(row):
        return row["img_path"].rsplit("-", 1)[0]

    ordered = sorted(rows, key=lambda row: (video(row), int(row["frame_number"])))
    return groupby(ordered, video)


def search(index, vectors):
    query = vectors[-1]
    if len(vectors) > 1:
        query = np.mean(vectors, axis=0)
        query /= np.linalg.norm(query)
    # A two-sided card can have two hits. Count each printing only once.
    hits = {}
    for score, key in index.search(query, top_k=10):
        hits.setdefault(key, round(score, 7))
        if len(hits) == 5:
            break
    return list(hits.items())


def score(expected, hits, cards):
    ids = [key for key, _ in hits]
    oracle = cards.get(expected, (None,))[0]
    return {
        "card": bool(ids and oracle and cards.get(ids[0], (None,))[0] == oracle),
        "exact": ids[:1] == [expected],
        "top5": expected in ids,
    }


def replay(rows, detector, embedder, index, cards, *, try_both=False):
    results = []
    for _, clip in clips(rows):
        history = deque(maxlen=WINDOW)
        for row in clip:
            path = row["img_path"]
            start = perf_counter_ns()
            image = cv2.imread(str(assets.FRAMES / path))
            if image is None:
                raise ValueError(f"Cannot decode {path}")
            decoded = perf_counter_ns()
            if detector is None:
                points = [[row[f"corner{i}_x"], row[f"corner{i}_y"]] for i in range(4)]
                detection = cv.DetectionResult(np.array(points, dtype=np.float32))
            else:
                detection = detector.detect(image, min_sharpness=SHARPNESS)
            located = perf_counter_ns()
            times = {"decode": decoded - start, "corners": located - decoded}
            rotated = False
            single, rolling = [], []
            if detection.card_present:
                crop = detection.dewarp(image)
                warped = perf_counter_ns()
                vector = embedder.embed(crop)
                embedded = perf_counter_ns()
                single = search(index, [vector])
                searched = perf_counter_ns()
                if try_both:
                    other = embedder.embed(cv.rotate_card_180(crop))
                    alternative = search(index, [other])
                    if alternative[0][1] > single[0][1]:
                        vector, single, rotated = other, alternative, True
                    times["orientation"] = perf_counter_ns() - searched
                history.append(vector)
                rolling = search(index, history)
                finished = perf_counter_ns()
                times.update(
                    warp=warped - located,
                    embed=embedded - warped,
                    single=searched - embedded,
                    rolling=finished - searched - times.get("orientation", 0),
                )
                times["total"] = finished - start
            else:
                # A miss cannot borrow a prediction from earlier frames.
                history.clear()
            key = row["card_id"]
            result = {
                "frame": path,
                "expected": key,
                "detected": detection.card_present,
                "window": len(history),
                "rotated": rotated,
                "ns": times,
            }
            for mode, hits in [("single", single), ("rolling", rolling)]:
                result[mode] = dict(hits=hits, **score(key, hits, cards))
            results.append(result)
    return results


def summarize(results, cards):
    def label(key):
        return " ".join(cards[key][1:3]) if key in cards else key

    summary = {"frames": len(results), "missed": sum(not r["detected"] for r in results)}
    summary["rotated"] = sum(r["rotated"] for r in results)
    stages = ("decode", "corners", "warp", "embed", "single", "orientation", "rolling", "total")
    summary["median_ms"] = {}
    for stage in stages:
        samples = [r["ns"][stage] for r in results if stage in r["ns"]]
        if samples:
            summary["median_ms"][stage] = round(float(np.median(samples)) / 1e6, 3)
    for mode in ("single", "rolling"):
        counts = {
            metric: sum(r[mode][metric] for r in results) for metric in ("card", "exact", "top5")
        }
        errors = Counter(
            f"{label(r['expected'])} -> {label(r[mode]['hits'][0][0])}"
            for r in results
            if r[mode]["hits"] and not r[mode]["exact"]
        )
        summary[mode] = dict(**counts, confusions=dict(errors.most_common()))
    return summary


def main():
    rows = assets.read_frames()
    source, cards = paper_catalog()
    index = assets.load_index()
    if not index.embedding_model.endswith(sha(weights.EMBEDDER)):
        raise ValueError("Reference index requires different embedder weights")
    audit = coverage(rows, cards, set(index.card_ids))
    print("Coverage:", {k: len(v) if isinstance(v, list) else v for k, v in audit.items()})
    here = Path(__file__).parent
    packages = tomllib.loads((here / "uv.lock").read_text())["package"]
    revision = next(
        p["source"]["git"].split("#")[-1] for p in packages if p["name"] == "collectorvision"
    )
    inputs = {
        "collectorvision": revision,
        "dataset": assets.DATASET,
        "frames_sha256": assets.IMAGE_HASH,
        "catalog": source,
        "paper_sha256": hashlib.sha256(json.dumps(cards).encode()).hexdigest(),
        "feed": assets.FEED,
        "index": index.version,
        "faces": len(index.records),
        "model": index.embedding_model,
        "detector_sha256": sha(weights.CORNER_DETECTOR),
        "versions": weights.BUNDLED_VERSIONS,
        "lock_sha256": sha(here / "uv.lock"),
        "script_sha256": sha(Path(__file__)),
        "python": platform.python_version(),
        "host": platform.platform(),
        "provider": "cpu",
        "threads": 4,
        "preprocessing": "OpenCV BGR, CollectorVision dewarp 448 RGB, Milo ImageNet",
        "min_sharpness": SHARPNESS,
        "window": WINDOW,
    }
    out = assets.DATA / "results"
    out.mkdir(exist_ok=True)
    embedder = cv.NeuralEmbedder(provider="cpu", num_threads=4)
    detector = cv.NeuralCornerDetector(provider="cpu", num_threads=4)
    summaries = {}
    decisions = hashlib.sha256()
    for name, locator in (("supplied", None), ("detected", detector), ("both", detector)):
        frames = replay(rows, locator, embedder, index, cards, try_both=name == "both")
        summaries[name] = summarize(frames, cards)
        for row in frames:
            ranks = [[key for key, _ in row[m]["hits"]] for m in ("single", "rolling")]
            decisions.update(json.dumps([name, row["frame"], ranks]).encode())
        (out / f"{name}.jsonl").write_text("".join(json.dumps(r) + "\n" for r in frames))
        for mode in ("single", "rolling"):
            metrics = summaries[name][mode]
            print(
                f"{name} {mode}: {metrics['card']} card, {metrics['exact']} exact, "
                f"{metrics['top5']} in top five / {len(frames)}",
                flush=True,
            )
    report = {
        "inputs": inputs,
        "coverage": audit,
        "results": summaries,
        "decisions": decisions.hexdigest(),
    }
    (out / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(out / "report.json", report["decisions"])


if __name__ == "__main__":
    main()
