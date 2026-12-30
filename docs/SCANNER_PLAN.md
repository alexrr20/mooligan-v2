# Offline card scanner

Plan for step 8 of the [roadmap](ARCHITECTURE.md#roadmap). **Status on 25 December 2026** — [Phase A is complete](../tools/scanner/RESULTS.md). Phase B is underway with an [offline phone clip pilot](../tools/scanner/README.md#phase-b-phone-clip-pilot). Training and camera integration are still to do.

## What the first version should feel like

Hold an iPhone over a stack of Magic cards and move through them one at a time. A haptic confirms each capture. See the card, set, collector number and running count. Keep scanning when a printing is ambiguous and resolve it at the end. Undo the last capture or change a quantity without leaving the scanner.

Start with English paper cards, including sleeved cards and reprints. Everything works offline after the catalog and scanner files are installed. No account is needed. A scan goes into an editable batch. **Only confirming the batch changes the collection.**

Use visible, editable defaults for language, condition and finish. Respect the printing's available finishes. Leave automatic foil detection, condition grading, broader language coverage and multi-card binder pages for later.

## Where the work lives

Keep the scanner in this repository. Add each component when its milestone needs it.

| Location | Responsibility |
|---|---|
| `tools/scanner/` | Standalone Python project with its own lockfile, capture tools, evaluation, training and export. Normal Cargo builds stay independent of Python. |
| `data/scanner/` | Local captures, reference images, checkpoints, indexes and run output. Already ignored by Git. Allow an external drive as the data root. |
| `crates/scanner/` | Shared Rust matching, evidence across frames and decisions about when to accept or ask for review. |
| `crates/core/` | Catalog lookup, validation and collection writes. |
| `apps/ios/` | Camera, on-device model execution, text recognition, feedback and batch review. |

Commit code, configurations and small benchmark summaries. Keep images, weights and generated indexes out of Git. The production scanner should discard camera frames after use. Save examples only in an explicit local capture session. Sync only the resulting collection edits.

Record the source and permitted uses of each dataset, model and index before using it. Check training and redistribution separately. Start with [CollectorVision's license options](https://github.com/HanClinto/CollectorVision/blob/main/COMMERCIAL_LICENSE.md), [Scryfall's download guidance](https://scryfall.com/docs/faqs/i-m-having-trouble-accessing-the-scryfall-api-or-i-m-blocked-17) and [Wizards' Fan Content Policy](https://company.wizards.com/en/legal/fancontentpolicy).

## A. Establish a baseline on the Mac

[Run the benchmark](../tools/scanner/README.md) with one command that can replay a fixed set of images offline and produce a report. No webcam, training run or changes to the app are needed for this step.

- [x] Create the isolated Python project. Separate asset preparation from evaluation. Pin the dataset, model, preprocessing, reference index and catalog versions in each report.
- [x] Open `data/scrollrack.sqlite` read-only. Use paper printings from `cards`. Score identity by `oracle_id` and exact printing by `cards.id`. Record missing IDs and images. Never open the user database for evaluation.
- [x] Replay HanClinto's [Sol Ring dataset](https://huggingface.co/datasets/HanClinto/solring-eval) against the full available MTG reference index using [CollectorVision](https://github.com/HanClinto/CollectorVision) as a baseline. Keep ground truth out of the candidate search. Confirm all 21 IDs are in the index and report any gaps.
- [x] Run first with the supplied corners, then with detected corners. Compare one frame against a rolling window of up to five frames in capture order. Reset between clips. Report failures to detect, top five candidates, exact hits and processing time per stage.
- [x] Save a short report with the reproduction command and the most common confusions. A second offline run should reproduce the same decisions.

**Checked against the December 7 default catalog.** Of 111,114 paper printings, 41 Sol Rings share one illustration. All 21 printing IDs in the [pinned benchmark metadata](https://huggingface.co/datasets/HanClinto/solring-eval/blob/11f4c7ba2201dfc67df88093ed49ca8013f23b14/corners.csv) resolve. The CSV labels 13 frames as MB1 and 19 as PHED. Their IDs resolve to PLST C18-222 and PLST C21-263 respectively. Join by ID, flag those differences and inspect the photos before attributing errors to the model.

The 307 frames come from 21 printings of one card. This is a stress test for reprints. The frames are too sparse to measure live scanning speed or duplicate handling.

## B. Build a realistic test and improve recognition

- [x] Compare corner ordering, crop alignment and a lower-left reprint stamp check on the [development frames](../tools/scanner/RESULTS.md#phase-b-development-replay).
- [x] Add offline video replay, provisional tracking, review suggestions and optional time-based labels. Smoke-test repeated copies with blank gaps.
- [ ] Validate the pilot on one short mixed stack of 8–10 physical cards before recording the larger sessions.

- [ ] Record short, labeled phone clips of about 100 physical cards in two sessions. Include a normal stack plus a separate challenge set with shared art, older frames, alternate treatments, double-faced cards, sleeves, dim light and glare. Include empty scenes, card backs and printings absent from the index.
- [ ] Record the expected sequence of physical copies. Include a card held still, a card briefly obscured, identical copies arriving in succession and a fast swap with no empty frame.
- [ ] Keep all footage of a physical copy together. Reserve separate sessions and copies for final testing. Tune thresholds on development clips only. For custom training, also hold back whole sets whose reference images enter the index only at evaluation time.
- [ ] Straighten the card and keep the high-resolution crop. Retrieve visual matches, then check the title, collector number, set code, symbol and reprint stamp where visible. Preserve letters and symbols in collector numbers. When a card is clear but the printing is uncertain, consider its other printings too.
- [ ] Compare visual matching alone, adding text and print details, then combining sharp frames. Track a card until it leaves or is replaced. Reset evidence on a change. Offer a manual increment when identical copies have no visible transition.
- [ ] Use agreement across frames, the gap between the top candidates and legible print details to decide when to accept. When evidence conflicts, queue the alternatives for review. When no card is plausible, wait for a clearer view. Freeze these rules before the final test.

**Decision after B.** Choose the next experiment from the errors. If supplied corners fix most misses, improve detection. If the correct card rarely reaches the shortlist, train the visual model. If the correct printing is usually present but loses to similar reprints, improve the detail checks first. If the baseline meets the goals and can be distributed, proceed to integration.

## C. Train locally where it helps

- [ ] On the M3 Pro with 36 GB of memory, test [PyTorch with MPS](https://developer.apple.com/metal/pytorch/) on a small sample. Measure throughput, peak memory and disk use over 200 training steps. Estimate a full run from those results. With about 18 GiB free at planning time, check space before fetching a full image library.
- [ ] If detection is the bottleneck, label corners on difficult frames and train a small four-corner detector. If reprints are the problem, train a verifier on pairs of similar printings using high-resolution crops of the details that differ.
- [ ] For retrieval, start with a pretrained MobileNetV3 Small, 224-pixel inputs and a 128-dimensional embedding. Train it to bring photos close to the matching reference. Include similar reprints in each batch. Generate perspective, blur, lighting and occlusion variations on demand. Keep real camera footage for evaluation.
- [ ] Compare against B on identical clips and index coverage. Keep the change only if it improves the measured failure without sacrificing acceptance precision or making the scanner too slow. Record the model, settings, seed and result.

## D. Bring the winning approach into Scroll Rack

- [ ] Index reference faces by printing ID and face index. Use `card_images` for the front and `card_faces` for additional image-bearing faces. Both sides resolve to one printing. Refresh new printings by computing their vectors with the existing model.
- [ ] Version the model, preprocessing and index together. Rebuild vectors when the embedding model changes. Verify downloads before switching, retain the last working pair and send unknown IDs to review. Test an interrupted update offline.
- [ ] Run camera capture, Vision OCR and Core ML inference on iOS. Pass observations to Rust through the planned UniFFI bindings. Replay shared examples across Python, Rust and iOS to check candidate ordering and acceptance decisions after export.
- [ ] Show the strongest candidates for ambiguous scans. Never silently choose the catalog's default printing. Support correction, removal, quantity changes and cancellation before saving.
- [ ] Add a transactional batch operation in [collection](../crates/core/src/collection/mod.rs) using printing, finish, condition and language. Test an invalid slot, a cancelled batch, repeated confirmation and sync. No partial saves or double additions.

## How we'll decide it's ready

Measure one decision per physical presentation on a held-out stack. Report the ordinary stack and difficult cases separately. Include misses, reviews and false captures. These are **proposed targets**, to revisit after the first real-device measurements.

| Measure | Initial goal |
|---|---|
| Correct card and exact printing on the first suggestion | 99.5% card identity and 98% exact printing across in-scope presentations, counting misses as failures |
| Automatic acceptance into the batch | Aim for 99.9% precision, counting wrong printings, extra copies and false captures as errors. At that threshold, aim to correctly accept at least 90% of the ordinary stack without review. |
| Responsiveness | Median under 200 ms from first clear frame to feedback. Report the 95th percentile and timeouts on a named iPhone. |
| Continuous scanning | 60 cards per minute on a mixed stack. Count missed and extra copies, then measure total time including corrections. |
| Offline footprint | Under 100 MB for models and index combined, excluding the existing catalog. |

The pilot can reveal failure modes but cannot establish 99.9% precision. Keep review available while gathering thousands of independent decisions across devices and sessions. Before release, run a long stack in airplane mode, verify the saved quantities against the expected list and check whether heat slows recognition.
