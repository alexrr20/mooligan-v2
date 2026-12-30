# Discover decks

**Proposed on 24 December 2026.** A follow-up to [decks and collection](ARCHITECTURE.md#roadmap). Start with Pauper and Commander on desktop. Keep the matching in Rust so the CLI and future mobile apps get the same answers.

## What the player sees

Open **Decks → Discover**, choose **My collection** or one owned group such as **Bulk box**, and pick a format. Show the number of decks searched, sources and last update. A search works offline without an account once the lists are installed. Changing filters or adding a card makes no requests to deck sites.

Show **Buildable now** first, followed by the closest matches. Allow a maximum number of missing copies, a completion budget in the selected marketplace, colors and a commander. Each result shows copies covered, copies missing, estimated cost and source. Open it to see exactly what is missing, view the original or save an editable copy. Only **Save as deck** creates a personal deck. It never changes ownership.

For a group, distinguish **missing from this box** from **need to buy**. If the box holds two Bolts and the collection holds four, a list needing four is two short in the box and costs nothing to complete from the collection. Show both figures. Rank by the selected pool and apply the budget to actual purchases.

## A. Prove the match offline

**First deliverable** — a proposed CLI command, `scrollrack discover --lists <directory> --format pauper --max-missing 5`. Read one exported list per file. Add `--group <id>` to restrict the pool. Return a ranked list, source filenames and rejected-list diagnostics without writing to the user database.

- [ ] Add `crates/core/src/discovery/` and a thin CLI command. Reuse [decklist parsing and resolution](../crates/core/src/decklist/mod.rs) and extract the [importer's commander handling](../crates/core/src/decks/mod.rs) for unsaved lists. Reject unreadable required lines, unresolved identities, unsupported required boards and empty decks. A partial import must never score as complete.
- [ ] Normalize each candidate to format, title, source reference and rows of `(board, oracle_id, quantity)`. Keep a valid printing ID for [legality checks](../crates/core/src/legality/mod.rs) and saving. Combine repeated rows. Validate the full list once per catalog and rules version. Separate failed or unknown checks from recommendations. Flag companion conditions the checker cannot verify.
- [ ] Load live collection counts once, summed by Oracle ID across printings, finishes, conditions and languages. For a selected live [owned group](../crates/core/src/groups/mod.rs), load its own counts separately. Exclude wishlists, friends and deleted rows. The existing `decks::owned_counts` requires a saved deck, so use a batch query here.
- [ ] Include main deck, commanders, companion and sideboard. Ignore maybeboard and tokens. Offer **Assume basic lands available**, on by default for Plains, Island, Swamp, Mountain and Forest. Keep snow basics and Wastes explicit. Label the assumption and remove assumed copies from both coverage totals. Each candidate gets the same inventory independently.

For each Oracle ID, sum required copies across included boards before subtracting available copies. Compute `short = max(required - available, 0)` for the chosen pool and again for the whole collection. A match is buildable when the pool shortage is zero. Show coverage as `(required - short) / required` over all counted copies. Handle zero counted copies without division. Compare against [shopping](../crates/core/src/decks/shopping.rs) with the same board and land options.

Use the [cheapest playable printing](../crates/core/src/decks/price.rs) per missing purchase in the selected market. Load prices in bulk and total in minor currency units. Show unknown prices explicitly and exclude incomplete estimates from budget filters. Sort by fewest missing copies, lowest known purchase total, then stable source ID. Offer cheapest first. Avoid cloning the collection or querying SQLite once per candidate card.

**Acceptance** — cover four copies split over boards and printings, a missing commander, an unpriced card, the Bulk box example and a malformed list. Run the same fixtures through core and CLI. Verify the collection, groups and saved decks stay unchanged.

## B. Give players decks to discover

- [ ] Build a small catalog from [MTGJSON deck files](https://mtgjson.com/downloads/all-files/) and a curated set of original or permissioned budget Commander and Pauper lists. Read the local bulk archive once per update. Filter by product type, then validate each deck. Keep personal Moxfield and Archidekt exports local and separate from any shared catalog.
- [ ] Map MTGJSON `commander`, `mainBoard` and `sideBoard` using `count` and [card identifiers](https://mtgjson.com/data-models/card/card-deck/). Check `scryfallId` against `scryfallOracleId`. Ignore display commanders and tokens. Deduplicate identical lists by format and sorted board, Oracle ID and quantity, retaining source links and credit.
- [ ] Store replaceable candidates in a separate local `discovery.sqlite` outside sync. Record source, external ID, URL, revision, format, title and required attribution. Stage updates, check schema, checksum and counts, then switch atomically. Preserve the last working catalog on failure. Revalidate after card catalog changes. Keep personal files intact across refreshes.
- [ ] Benchmark 10,000 synthetic candidates against small and large inventories. Record cold and warm timings, memory and catalog size. Aim for a warm search under 500 ms on the development Mac.
- [ ] Separately, try the actual starter catalog against a few representative bulk boxes locally. Record how many distinct lists are buildable, within five copies or within €5 in each format. Review the first ten results for repetitive variants. If bulk yields few useful matches, add more low-cost lists before expanding formats.

**Baseline checked on 24 December.** The [23 December index](https://mtgjson.com/api/v5/DeckList.json) had 206 Commander Deck entries before deduplication. All 91 printing rows in [Breed Lethality](https://mtgjson.com/api/v5/decks/BreedLethality_C16.json) matched their Oracle IDs in the local catalog. The list has 99 main-deck copies and one commander. A fixture holding its 79 nonbasic copies should show 79/79 with ordinary basics assumed and 79/100 with that option off.

## C. Connect the desktop

- [ ] Add Discover to the [Decks view](../crates/desktop/src/decks_view.rs). Run queries off the UI thread through [UserData](../crates/desktop/src/user_data.rs). Discard stale responses after filter, collection, group, marketplace or catalog changes. Distinguish an empty inventory, no installed lists, no matches and an outdated catalog.
- [ ] Preview the list and reuse the [shopping dialog](../crates/desktop/src/shopping_dialog.rs) with precomputed purchase shortages. Recheck inventory before saving. Prefer owned printings, fill missing slots with playable printings and reuse the transactional deck writer. Preserve boards and quantities. A cancelled or failed save leaves no deck behind.
- [ ] Test offline with both community sources disabled. Import a bulk CSV into an owned group, find a deck one copy short, add that copy to the group and verify the deck moves into Buildable now. Save once and check that the editor and shopping list agree under the same options.

**First release** — ship A through C with an installable starter catalog and local exports. Start the access discussions in D while building A.

## D. Add community lists within an agreed request budget

The likely JavaScript reference is [MarioMH8/moxfield-api](https://github.com/MarioMH8/moxfield-api). Its [v2.1.0 lookup](https://github.com/MarioMH8/moxfield-api/blob/v2.1.0/src/api/deck-list/deck-list.api.ts) accepts a deck ID or URL. The [development branch at be7c3ec](https://github.com/MarioMH8/moxfield-api/blob/be7c3ec0b69838ce4d1e526dadcb64b2b52f1142/src/api/deck-search/deck-search.api.ts) adds paginated search. Use the response shapes as a reference for two small Rust operations, `search_page` and `fetch_deck`. Keep JavaScript out of the app. Preserve the [MIT notice](https://github.com/MarioMH8/moxfield-api/blob/v2.1.0/LICENSE) if incorporating code.

- [ ] Confirm public search, individual reads, cache lifetime, redistribution of normalized lists, attribution, removal and traffic limits separately with each provider. [Moxfield invites requests for some noncommercial uses](https://www.reddit.com/r/Moxfield/comments/1ubbry2/deck_api_no_longer_works/) via support@moxfield.com. [Archidekt staff welcome API reads](https://archidekt.com/forum/thread/2832338), while the [published terms](https://archidekt.com/terms) restrict automated requests. Ask specifically about discovery. Keep automated discovery off per source until covered. If access only covers individual links, limit it to those links and keep exports available.
- [ ] Start with synthetic JSON fixtures. For Moxfield, validate public visibility and ID, read `boards.*.cards`, quantities and `card.scryfall_id`, and resolve printings locally. Test partners and companions without double counting. For Archidekt, share the [existing reader](../crates/core/src/deck_sites/read.rs) and test category exclusions. Keep the current [link importer](../crates/core/src/deck_sites/mod.rs) independent. Its downloader merges 401, 403 and 404, which discovery must distinguish.
- [ ] If redistribution is covered, run one catalog builder for all installations. Prefer an approved bulk feed when available. Otherwise request one public search page each for Pauper and Commander. Use summary IDs and revisions to skip unchanged lists. Prioritize scheduled visibility checks, then new or changed budget lists, rotating commanders and archetypes to diversify the sample.
- [ ] Keep provider credentials on the builder. Publish compact versioned snapshots with source links. Devices check a small manifest at most daily when updates are enabled and download only changed versions. Never send collections, group contents or personalized queries upstream.

**Proposed pilot limits per provider** — these are Scroll Rack's starting limits. Apply any stricter provider instructions.

| Control | Starting value |
|---|---|
| Concurrency and pacing | One active request, at least five seconds between starts, no bursts |
| Rolling 24-hour budget | 20 requests total across the builder, including failures and retries. At most two search pages and 18 detail requests. Persist counters across restarts. |
| Cache | Deduplicate queued IDs. Reuse unchanged lists, recheck visibility within seven days or sooner if required. Prioritize rechecks over growth. Expire unverified records. |
| Throttling | On 429, stop the run, honor `Retry-After` and wait at least until the next daily run. On timeouts or 5xx, allow one delayed retry within budget. |
| Access and removal | Pause the provider on 401, 403 or an unexpected challenge. Remove confirmed private, unlisted, deleted or missing decks from subsequent snapshots. Enforce expiry on devices too. |

At 18 detail reads per day, weekly rechecks alone support at most 126 decks per provider before failures. Start with a few dozen per source. Seek an approved feed before increasing coverage. Never fetch a deck per result on every device.

**Acceptance** — use a fake clock and mock server to test pagination, repeated IDs, rate limits across restarts, changing visibility, stale data and malformed responses. Verify a disabled source makes zero calls. Test one approved source at a time and record request counts, cache hits, rejected decks and unique useful additions.

## Later

Let players reserve copies for specific assembled decks once they can mark which decks are built. Today, saved lists can be ideas that share cards. Explore substitutions separately, show each proposed swap and rerun legality checks. Keep adapted lists separate from exact matches.
