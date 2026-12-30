# Sol Ring benchmark · 25 December 2026

**First recommendation for Phase B** — keep the rolling search. Try refining the detected card edges and checking the lower-left reprint stamp on high-resolution crops before training a new embedding model. Measure both changes on a separate stack.

## Results

All 307 frames from 21 clips were decoded and passed the detector's presence threshold. Each cell counts frames. Repeated frames from the same clip are correlated. This tests similar printings of one card, so it cannot estimate general recognition accuracy, live scanning speed or the safety of automatic acceptance.

| Corners | History | Correct Oracle card first | Correct printing first | Printing in top five |
|---|---|---:|---:|---:|
| Supplied | Single | 307 | 280 (91.2%) | 307 |
| Supplied | Up to five | 307 | 282 (91.9%) | 307 |
| Detected | Single | 288 | 202 (65.8%) | 266 |
| Detected | Up to five | 302 | 240 (78.2%) | 294 |
| Detected, try 180° too | Single | 291 | 207 (67.4%) | 271 |
| Detected, try 180° too | Up to five | 302 | 241 (78.5%) | 294 |

- With detected corners and history, 42 of the 67 misses ranked second. The three most frequent errors were C18 222 → PLST C18-222 (18 frames), PLST C21-263 → C21 263 (10), and AFC 215 → MOC 381 (8).
- Using the benchmark corners recovered 42 more first choices on balance. Those corners were computed using the known reference image, so this measures sensitivity to alignment. It cannot predict how much a better live detector would gain.
- All 25 remaining rolling errors with supplied corners were originals mistaken for The List reprints (18 C18 and 7 C21). The correct original was second every time.
- Trying both orientations chose the rotated crop 17 times and gained one net rolling hit. That extra pass looks expensive for the gain. This test was added after inspecting the initial errors.

## Timing

M3 Pro, macOS 27.0.1, Python 3.14.5, ONNX Runtime CPU with four inference threads. Median milliseconds per frame on one local run, excluding startup. Total includes JPEG decoding and both ranking experiments. Individual medians need not sum to the total.

| Mode | Decode | Corners | Warp | Embed | Single search | Rotation check | Rolling search | Total |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Supplied | 2.13 | 0.02 | 0.45 | 22.52 | 1.60 | — | 1.50 | 28.40 |
| Detected | 2.36 | 16.90 | 0.45 | 24.65 | 1.69 | — | 1.64 | 47.89 |
| Both orientations | 2.36 | 16.43 | 0.46 | 24.30 | 1.67 | 24.17 | 1.61 | 71.58 |

## Coverage and reproduction

After [preparation](README.md), from the repository root run

```sh
tools/scanner/.venv/bin/python tools/scanner/benchmark.py
```

[HanClinto's benchmark](https://huggingface.co/datasets/HanClinto/solring-eval/tree/11f4c7ba2201dfc67df88093ed49ca8013f23b14), Cornelius 2.12, Milo 1.0.0, Scryfall MTG index v124 (115,128 faces, 110,988 printings) and Scroll Rack's `default_cards-20261207T100620.jsonl.gz` (111,114 paper printings). All 21 expected IDs occur in both. The 162 local printings missing from the index match exactly the rows lacking a normal image URL. The index has 36 additional printing IDs.

The CSV calls two clips MB1 and PHED. I checked the first frame of each. Both show a lower-left stamp with C18 222 and C21 263 respectively, consistent with the PLST IDs in the catalog. All 32 frames were scored by UUID.

Repeated offline runs produced the same ordered top-five decisions across all six configurations. Expected SHA-256 from the runner:

```text
ce0753e1b0c0f037fc84592ec0aad55517701df18a86a900b07e3ff88afca01b
```

## Phase B development replay

Run `tools/scanner/.venv/bin/python tools/scanner/experiment.py` from the repository root after Phase A preparation. These are development results on the same 307 Sol Ring frames used to choose the changes. The runner knows video boundaries. A mixed stack with unseen copies and no supplied boundaries is still needed.

| Experiment | Exact first | Exact in top five |
|---|---:|---:|
| Phase A detected, rolling | 240 (78.2%) | 294 |
| New crop, single | 209 (68.1%) | 282 |
| New crop and stamp, single | 231 (75.2%) | 282 |
| New crop, rolling | 251 (81.8%) | 306 |
| New crop and stamp, rolling | 278 (90.6%) | 306 |

The original postprocessing sometimes reused one corner under skew. The new path orders the four predictions around their convex hull and assumes the top edge of the card is uppermost. We tried fitting lines to the outer edges. That improved geometric agreement with the supplied corners but lowered the exact rolling count to 213. We kept the ordered predictions and trimmed about 1% at each edge for the embedding instead.

On the full crop, a light mark beside a dark footer provides evidence for a reprint. Low contrast or an unclear mark can give no verdict. Over up to five frames, this corrected 18 C18 originals and 9 PLST C21-263 reprints without losing any previously correct first choices on this dataset. CM2 217 confused with CLB 871 (10 frames) and C17 223 confused with MKC 237 (6) remain the largest errors. Two runs produced identical non-timing outputs. This test measures first choices before confidence filtering.

A separate video smoke test used still frames repeated to simulate two C18 presentations followed by the PLST reprint with blank gaps. The runner proposed all three in order, each for review. This checks decoding, timestamps, counting and scoring. It provides no evidence yet about motion, glare or hand occlusion.
