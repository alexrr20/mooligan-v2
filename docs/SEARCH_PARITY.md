# Search parity with Scryfall

**Status: open, needs more work.** Offline search accepts all of Scryfall's
documented syntax, but some queries still return slightly different results
from scryfall.com. This page tracks what differs, what we know about why, and
how to keep investigating.

Last measured 2026-12-08 against a `default_cards` import from 2026-12-07:
155 of 205 test queries returned exactly Scryfall's count (`in:booster` has
been supported since then, so it's now 156). For about 92% of cards, the
printing we show for a card is the same one Scryfall shows. Full results:
[`tools/scryfall-parity/results-2026-12-08.txt`](../tools/scryfall-parity/results-2026-12-08.txt).

## Known differences

Counts are Scryfall vs. ours.

### Rules we inferred from the data and haven't matched exactly
Scryfall doesn't document these; we rebuilt them from card data and checked
them against Scryfall's counts.

| Query | Scryfall | Ours | Notes |
|---|---|---|---|
| `is:atypical` / `is:default` | 10832 / 33699 | 10744 / 33723 | Heuristic frame definition |
| `is:new r:mythic` | 2905 | 2798 | Couldn't pin down which frames count as "new" |
| `is:commander` | 3925 | 3939 | |
| `is:brawler` | 2548 | 2555 | |
| `is:duelcommander` | 3708 | 3710 | |
| `is:alchemy`, `mv=3 st:alchemy` | 855 / 227 | 875 / 233 | Scryfall hides some Arena reprints in Alchemy sets; rule unknown |
| `is:modal` | 824 | 818 | |
| `pow>tou c:w t:creature` | 695 | 690 | Multi-faced stat comparison rules |
| `in:rare -rarity:rare t:planeswalker` | 14 | 17 | Scryfall's `in:` seems to ignore Secret Lair printings |
| `is:funny` | 1583 | 1579 | |
| `t:emblem`, `t:stickers` | 90 / 48 | 89 / 49 | Default-visibility edge cases |
| `devotion:{u/b}{u/b}{u/b}` | 248 | 250 | |
| `m:2WW`, `m>3WU` | 845 / 81 | 847 / 80 | |

### Not derivable from Scryfall's bulk data
- `is:scryfallpreview`: 6 vs 111. The download doesn't contain what Scryfall uses for this.
- Default printing (which printing represents a card under `unique:cards`):
  matches Scryfall for ~92% of cards. The rest look like stale or hand-picked
  choices on Scryfall's side.
- Tagger tags (`art:`, `function:`, …) and `cube:` aren't in any download. They
  return a "can't be searched offline" error by design.

### Expected: data scope and freshness
- `lang:`, `lang:any`, `in:<language>`: need an `all_cards` import
  (`scrollrack import --kind all`). A `default_cards` catalog only has the few
  cards printed solely in another language.
- Off by a handful on large queries (`is:spell` 32714 vs 32717, `date>=…`,
  `year<=1994`, prices like `tix>15.00`): the bulk file is up to a day older
  than the live API, and prices change daily. Re-measure on a fresh import
  before treating these as bugs.
- `m:{0}` is rejected: `ManaCost::parse_query` treats an empty cost as an error.

## Where the logic lives
- `crates/core/src/search/sql.rs`: what each filter, `is:` flag and land cycle
  means, and the default-visibility rules. Comments there record the Scryfall
  counts each rule was checked against.
- `crates/core/src/search/mod.rs`: `unique:`, `prefer:` / default printing,
  `order:`.
- `crates/core/src/search/functions.rs`: `m:`, `devotion:`, regex, `~`
  self-references.
- `crates/core/src/catalog/derive.rs`: `new:*`, `prints`/`sets` counts,
  `is_default`.

## How to investigate
Use the scripts in [`tools/scryfall-parity/`](../tools/scryfall-parity/README.md).
They compare our results with Scryfall's API and cache every response, so
re-running costs no requests. **Scryfall rate-limited this machine once:
always keep the built-in spacing (≥1.2 s between requests) and the cache.**

A good next step for each row above: probe the query on Scryfall with
`--full` to get names and printings, diff against ours, and look at what the
odd cards out have in common.
