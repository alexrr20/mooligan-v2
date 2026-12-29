"""Replay a development clip locally. Labels are only read after recognition."""

import argparse
import csv
import json
import math
from collections import Counter
from pathlib import Path

import cv2

import assets
from recognition import Scanner

SAMPLE_HZ = 6


def samples(path, rotation=0):
    if not path.is_file() or path.suffix.lower() not in {".mov", ".mp4", ".m4v"}:
        raise ValueError(f"Expected a local MOV, MP4 or M4V file: {path}")
    video = cv2.VideoCapture(str(path.resolve()))
    try:
        if not video.isOpened():
            raise ValueError(f"Cannot open video {path}")
        fps = video.get(cv2.CAP_PROP_FPS)
        if not math.isfinite(fps) or fps <= 0:
            raise ValueError("Video has no usable frame rate")
        index = 0
        last = -1
        due = 0
        while video.grab():
            # Prefer presentation timestamps for variable-frame-rate phone recordings.
            seconds = video.get(cv2.CAP_PROP_POS_MSEC) / 1000
            if not math.isfinite(seconds) or seconds <= last:
                seconds = max(index / fps, last + 1 / fps)
            last = seconds
            index += 1
            if seconds + 1e-6 < due:
                continue
            ok, image = video.retrieve()
            if not ok:
                raise ValueError(f"Cannot decode video frame {index}")
            if rotation:
                image = cv2.rotate(
                    image,
                    {
                        90: cv2.ROTATE_90_CLOCKWISE,
                        180: cv2.ROTATE_180,
                        270: cv2.ROTATE_90_COUNTERCLOCKWISE,
                    }[rotation],
                )
            yield round(seconds, 4), image
            due = (math.floor(seconds * SAMPLE_HZ + 1e-6) + 1) / SAMPLE_HZ
        if not index:
            raise ValueError("Empty or unsupported video")
    finally:
        video.release()


class Tracker:
    """Group sampled frames independently of the expected cards or their timings."""

    def __init__(self, scanner):
        self.scanner = scanner
        self.last = None
        self.track = 0
        self.gap = 0

    def step(self, seconds, observation):
        if observation is None:
            self.gap += 1
            if self.gap >= 2:
                self.last = None
                self.scanner.history.clear()
            return {"seconds": seconds, "track": None}
        self.gap = 0
        if self.last is None or self.last @ observation.vector < 0.55:
            self.track += 1
            self.scanner.history.clear()
        self.last = observation.vector
        ranks = self.scanner.rank(observation)
        return {
            "seconds": seconds,
            "track": self.track,
            "sharpness": observation.sharpness,
            "stamp": observation.stamp,
            **ranks,
        }


def proposals(frames):
    """One review suggestion per visible track. Never modify a collection."""
    tracks = {}
    for frame in frames:
        if frame["track"] is not None:
            tracks.setdefault(frame["track"], []).append(frame)
    for track, items in tracks.items():
        # Motion during a swap can spoil the first and last samples.
        sharp = sorted(items, key=lambda x: x["sharpness"], reverse=True)[:5]
        votes = Counter(f["rolling_stamp"][0][0] for f in sharp)
        key, count = votes.most_common(1)[0]
        if count < 2:
            continue
        matching = [f for f in sharp if f["rolling_stamp"][0][0] == key]
        best = max(matching, key=lambda f: f["rolling_stamp"][0][1])
        hits = best["rolling_stamp"]
        # Similarities are visual scores, even when the stamp changed the order.
        gap = hits[0][1] - hits[1][1]
        confident = count >= 3 and count == len(sharp) and hits[0][1] >= 0.8 and gap >= 0.04
        yield {
            "track": track,
            "start": items[0]["seconds"],
            "last": items[-1]["seconds"],
            "time": best["seconds"],
            "id": key,
            "status": "suggest" if confident else "review",
            "candidates": hits,
        }


def read_labels(path, cards):
    """One row per physical presentation, including identical copies. Gaps are negatives."""
    ids = {(code, number): key for key, (_, code, number, _) in cards.items()}
    labels = []
    with path.open(newline="", encoding="utf-8-sig") as file:
        reader = csv.DictReader(file)
        if reader.fieldnames != ["start", "end", "copy", "set", "number"]:
            raise ValueError("Expected columns start,end,copy,set,number")
        for r in reader:
            start, end = float(r["start"]), float(r["end"])
            key = ids.get((r["set"].strip().upper(), r["number"].strip()))
            previous = labels[-1]["end"] if labels else 0
            if not (previous <= start < end and math.isfinite(end) and key and r["copy"].strip()):
                raise ValueError(f"Invalid time range, copy or printing on row {reader.line_num}")
            labels.append({"start": start, "end": end, "copy": r["copy"].strip(), "id": key})
    return labels


def evaluate(labels, guesses):
    # Assign by the chosen frame only. Count surplus guesses and background captures.
    counts = Counter(presentations=len(labels), extra=len(guesses))
    for label in labels:
        observed = next((p for p in guesses if label["start"] <= p["time"] < label["end"]), None)
        if observed is None:
            counts["missed"] += 1
            continue
        counts["extra"] -= 1
        counts["exact" if observed["id"] == label["id"] else "wrong"] += 1
        counts["top5"] += int(any(key == label["id"] for key, _ in observed["candidates"]))
    return dict(counts)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("video", type=Path)
    parser.add_argument(
        "--rotate",
        type=int,
        choices=(0, 90, 180, 270),
        default=0,
        help="additional clockwise rotation after video metadata",
    )
    parser.add_argument("--labels", type=Path, help="independent timeline CSV for this video")
    args = parser.parse_args()
    scanner = Scanner()
    names = {r.id: r.name for r in scanner.index.records}
    tracker = Tracker(scanner)
    frames = [
        tracker.step(t, scanner.observe(image)) for t, image in samples(args.video, args.rotate)
    ]
    guesses = list(proposals(frames))
    report = {
        "video": args.video.name,
        "rotate": args.rotate,
        "catalog": scanner.source,
        "index": scanner.index.version,
        "sample_hz": SAMPLE_HZ,
        "proposals": guesses,
        "frames": frames,
    }
    for guess in guesses:
        key = guess["id"]
        metadata = scanner.cards.get(key)
        if not metadata:
            guess["status"] = "review"
        printing = " ".join(metadata[1:3]) if metadata else "outside local catalog"
        guess["name"] = names[key]
        guess["printing"] = printing
        print(f"{guess['start']:6.2f}s  {guess['status']:7}  {names[key]}  {printing}")
    if args.labels:
        labels = read_labels(args.labels, scanner.cards)
        if labels and labels[-1]["start"] > frames[-1]["seconds"]:
            raise ValueError("Label starts past the last sampled frame")
        report["evaluation"] = evaluate(labels, guesses)
        print(report["evaluation"])
    out = assets.DATA / "results" / "pilot"
    out.mkdir(parents=True, exist_ok=True)
    target = out / (args.video.name + ".json")
    target.write_text(json.dumps(report, indent=2) + "\n")
    print(f"{len(frames)} samples, {len(guesses)} proposals. {target}")


if __name__ == "__main__":
    main()
