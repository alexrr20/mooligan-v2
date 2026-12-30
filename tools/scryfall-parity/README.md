# Scryfall parity tools

Compare Scroll Rack's offline search against Scryfall's live search. See
[`docs/SEARCH_PARITY.md`](../../docs/SEARCH_PARITY.md) for the known differences.

- `probe.py`: query Scryfall's API with an on-disk cache (`cache/`, git-ignored).
  It never requests the same URL twice, waits ≥1.3 s between requests, pauses
  120 s on HTTP 429, and stops at 350 requests (tracked in `request_count.txt`;
  delete that file to reset the cap).
  `python3 -I probe.py [--full] [--extra '&unique=prints'] 'QUERY' ...`
- `queries.txt`: the parity query set, one per line.
- `parity.py`: compares `ours.tsv` with Scryfall for every query in
  `queries.txt`. `python3 -I parity.py count` shows how many queries aren't
  cached yet.
- `results-2026-12-08.txt`: the last full run.

## Running a comparison

From the repo root, with a catalog imported by the current code:

```sh
export PATH="$(brew --prefix rustup)/bin:$PATH"
SCROLLRACK_DB=data/scrollrack.sqlite \
PARITY_QUERIES=tools/scryfall-parity/queries.txt \
PARITY_OUT=tools/scryfall-parity/ours.tsv \
  cargo test --release -p scrollrack-core parity_dump -- --ignored
cd tools/scryfall-parity
python3 -I parity.py count   # new queries cost one API request each
python3 -I parity.py > results-$(date +%F).txt
```

Each line is `OK`/`DIFF`, the query, Scryfall's count, ours, our time, whether
the first 30 names are in the same order, and (for small results) the cards
only one side found.
