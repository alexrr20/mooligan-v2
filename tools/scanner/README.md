# Scanner benchmark

Replay HanClinto's Sol Ring videos against the complete MTG index on CPU. See the [Phase A results](RESULTS.md) and [scanner plan](../../docs/SCANNER_PLAN.md).

## Prepare once with a network connection

From the repository root, use Python 3.12–3.14, Git with `clone --revision`, Git LFS and uv. Have an imported Scroll Rack catalog at `data/scrollrack.sqlite`. Only this catalog is opened, read-only.

```sh
cd tools/scanner
uv sync --locked
.venv/bin/python assets.py
```

If uv is unavailable, install it in a separate environment from the repo root with `python3 -m venv data/scanner/bootstrap` and `data/scanner/bootstrap/bin/pip install uv`. In the steps above use `../../data/scanner/bootstrap/bin/uv` in place of `uv`.

By default the dataset, reference index and reports live under the ignored `data/scanner/` directory. To use another drive, set `SCANNER_DATA` to an absolute directory before both preparation and replay. Preserve that cache to reproduce an older run if upstream stops serving the pinned index assets.

## Replay offline

From the repository root, without activating a shell environment or invoking the installer:

```sh
tools/scanner/.venv/bin/python tools/scanner/benchmark.py
```

The runner checks the metadata and every JPEG before scoring. A missing or changed file stops the run, so a partial dataset cannot inflate accuracy. The report lists catalog and index gaps, including missing reference image URLs. Scores use the local paper printing IDs and Oracle IDs. The full index stays searchable even when a reference is newer than the local catalog.

Each run replaces the files in the scanner data directory under `results/`.

- `report.json` records versions, input hashes, coverage, metrics, confusions and median stage times. Compare `decisions` between runs to check all ordered top-five printing IDs across frames and modes, independent of timings.
- `supplied.jsonl` uses the benchmark's normalized corners. Those depend on the known reference and serve as a diagnostic.
- `detected.jsonl` uses Cornelius with its default sharpness threshold of 0.02.
- `both.jsonl` additionally tries a 180° rotation of every detected crop and uses whichever has the higher first-match similarity.

Each line has one frame, its expected ID, stage times in nanoseconds and two ranked lists of printing IDs and similarity scores. Scores are not probabilities. Each search keeps the best face per printing. The rolling query averages the current embedding with up to four preceding embeddings, then normalizes the result. A new video or missed detection clears history. Misses count against all accuracy measures. Neither search uses the expected ID or set as a filter.

Run the small tests from this directory with `.venv/bin/python -m unittest -v`. They need no images or catalog.

## Sources

- [Sol Ring Temporal Eval](https://huggingface.co/datasets/HanClinto/solring-eval/tree/11f4c7ba2201dfc67df88093ed49ca8013f23b14), © 2026 HanClinto Games, LLC, [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/). The original frames and metadata stay local.
- [CollectorVision](https://github.com/HanClinto/CollectorVision/tree/5b562f4ec62fed6938891c4f2209426ff5a07c0a) provides inference and bundled Cornelius and Milo weights. This experiment uses the [AGPL project](https://github.com/HanClinto/CollectorVision/blob/5b562f4ec62fed6938891c4f2209426ff5a07c0a/COMMERCIAL_LICENSE.md) only in the isolated Python environment.
- [CollectorVisionCatalog](https://github.com/HanClinto/CollectorVisionCatalog/tree/d94c6ee0a193c1106ff31d5988f3f7c1bceadc62) provides the Scryfall MTG reference index. Review terms separately before training or distributing assets. The app does not bundle these dependencies.

## Phase B phone clip pilot

Start with **one 20–30 second video of 8–10 cards**. Use normal indoor light, the rear camera at 1080p and a steady phone. Show one upright card at a time for about two seconds with all four corners visible. Leave half a second of empty table between cards. If possible, include a sleeve and two copies of the same printing in succession. Keep the stack in order so the set and collector numbers can be checked later. No need to extract photos or annotate frames.

Put the clip in `data/scanner/pilot/` under a unique filename. From the repository root run

```sh
tools/scanner/.venv/bin/python tools/scanner/pilot.py data/scanner/pilot/stack01.mov
```

This offline tool accepts MOV, MP4 and M4V. If the decoded video is sideways, use `--rotate 90` or `--rotate 270` for additional clockwise rotation. The runner samples six frames per second, groups consecutive similar observations and suggests a printing for each track with at least two agreeing samples among its five sharpest frames. It tolerates a single missed detection and resets after two misses or a large change in visual similarity. A fast swap between lookalikes can merge two copies. All thresholds are provisional. Neither `review` nor `suggest` writes to the collection.

Results under `data/scanner/results/pilot/<filename>.json` include timestamps, candidates, stamp evidence and the selected printing. Replaying a filename replaces its report. No video, audio or predictions are uploaded. Preserve original clips separately from the benchmark dataset. Use different physical copies and recording sessions for development and final testing. Keep the final clips aside until the rules are frozen.

### Optional labels for scoring

After checking the actual cards, supply an independent UTF-8 CSV using `--labels data/scanner/pilot/stack01.csv`. Use seconds from the beginning of the clip. Each row represents a physical presentation from its first visible frame up to, but excluding, its removal. Unlabeled time counts as background, so label the whole clip. Use a stable physical copy ID and the catalog set code and collector number. Preserve leading letters, suffixes and symbols.

```csv
start,end,copy,set,number
1,3,copy01,C18,222
4,6,copy02,C18,222
7,9,copy03,PLST,C18-222
```

The runner finishes recognition before reading the CSV. It compares the first proposal whose selected frame falls in each interval with the expected UUID. Additional proposals count as extras, including those outside labeled intervals. This pilot expects cataloged printings. It has no automatic protection against reusing the same physical copy across different sessions.

### Reproduce the development experiment

```sh
tools/scanner/.venv/bin/python tools/scanner/experiment.py
```

This writes `results/phase-b.jsonl` under the scanner data root. It uses the same pinned inputs as Phase A, with ordered Cornelius vertices, a small crop inset for visual search, and a separate 630 × 880 crop for the footer. The stamp heuristic only reorders an original and its matching PLST reprint when both are already in the top five. See [the findings](RESULTS.md#phase-b-development-replay).
