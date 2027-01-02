# Architecture

An MTG companion app for desktop and mobile. Solo hobby project, no release pressure, so the design favors native quality and learning over shipping speed.

## Principles

1. **Local-first.** Every feature works offline. The device's SQLite database is what the UI reads from; the network only syncs it.
2. **One core, many shells.** All domain logic lives in a shared Rust core. UIs are thin native layers on top.
3. **Postgres is the source of truth** for user data. The card catalog comes from Scryfall and is not user data.
4. **Local features come before sync.** The app must be useful on a single device before sync exists. The data model is sync-ready from day one so sync can be added without restructuring.
5. **Accounts are optional.** Without one, the app stays fully usable on a single device. Only sync, friends and trades need an account.

## Overview

```
                      ┌──────────────────────────────┐
  Scryfall bulk data ─▶   Rust core (shared)         │
  (periodic download) │   - card catalog + search    │
                      │   - decks, legality          │
                      │   - collection               │
                      │   - sync client              │
                      │   SQLite (rusqlite)          │
                      └───┬────────────┬─────────────┘
                 direct   │            │  UniFFI bindings
                    ┌─────▼────┐  ┌────▼──────┐  ┌──────────────┐
                    │ GPUI     │  │ SwiftUI   │  │ Jetpack      │
                    │ desktop  │  │ iOS       │  │ Compose      │
                    └──────────┘  └───────────┘  └──────────────┘
                                       │
                         sync (user data only, when signed in)
                                       ▼
                            Account server (Axum) ──▶ Postgres
```

## Stack

| Layer | Choice | Notes |
|---|---|---|
| Core | Rust (cargo workspace) | All domain logic, storage, sync client |
| Local storage | SQLite via `rusqlite` | Two files: the card catalog and user data |
| Desktop | GPUI + `gpui-component` | Calls the core directly |
| iOS | SwiftUI | Core exposed through UniFFI |
| Android | Jetpack Compose | Core exposed through UniFFI. Comes after iOS |
| Server DB | PostgreSQL (19 targeted; 17+ is fine) | Source of truth for user data |
| Sync | Own server (Rust, Axum + `sqlx`) | One `POST /v1/sync` sends changes and returns news. Stateless; runs as a container |
| Sign-in | One-time codes by email | Each device's token is in the system keychain, or in a file in the Mac releases (see [Installing and updating](#installing-and-updating)) |

### Rejected options

- **ElectricSQL:** its shapes cover one table each, so telling whether incoming rows already include our own last push means reconciling several streams. It would still need our own write API, auth proxy and Rust client. What it would add is live push.
- **Zero, TanStack DB, Replicache:** their clients are JS/TS only, so they don't work with a Rust core or native UIs. Replicache is also in maintenance mode.
- **Convex:** a good product, but it replaces Postgres instead of sitting on top of it, and it would be a second backend. Its sync is not offline-first.
- **MySQL:** the sync engines are built on Postgres logical replication, and Postgres's `jsonb`, arrays, `pg_trgm` and full-text search suit card data.
- **Live multiplayer features** (shared life counter, drafts, live trade sessions): out of scope for now. Trades are proposals that each person answers in their own time (see [Social features](#social-features)).

## Data

### Card catalog (read-only, local)

- Source: [Scryfall bulk data](https://scryfall.com/docs/api/bulk-data), not the per-request API.
- Imported into local SQLite on each device. Not synced through Postgres.
- **Kept up to date** by the desktop app while it's open (`crates/core/src/refresh`, `crates/desktop/src/card_data.rs`): the cards, sets and drops once they're a day old, the price history once it's a week old. It looks 10 seconds after the start and then at least every hour.
  - When things were last imported, looked for in vain, or failed is in the catalog's `meta`, so a restart doesn't start over, and an import by the CLI counts. If Scryfall has nothing newer, it's asked again after 6 hours. After a failure it waits 15 minutes, then four times as long each time, up to a day.
  - Each import is one transaction in WAL mode: searches go on with the old catalog, edits of decks aren't held up, and a failed or interrupted import changes nothing. A full one takes about 20 seconds. Then `Revision::catalog` has the open views load again.
  - The [settings](#settings-page) can turn it off, and have buttons to update the cards or the prices at once. Updating the prices gets the cards too, as the current prices are in the same file; the history isn't downloaded again if that was done today.
  - Without a catalog, the app opens on a start screen with a button to download the cards, and downloads nothing before it's clicked. With one from before a schema change, as after an update of the app, it gets the cards by itself on that screen. Then it goes on without a restart, and the price history follows on its own. A file that isn't a catalog, or one from a newer version, is left alone.
  - A lock file next to the catalog keeps the CLI and other instances of the app from updating at the same time.
- Searchable fully offline with Scryfall's full search syntax, e.g. `t:creature c:g cmc<=3 o:"draw a card"`. Some results still differ slightly from scryfall.com; see [SEARCH_PARITY.md](SEARCH_PARITY.md).
- For people who don't know the syntax, the Search tab has filter controls (colors, type, mana value, set, …). The query text is their only state: `crates/core/src/search/filters.rs` reads the filters out of a query and edits single terms in it, so typing and clicking stay in step and any UI can reuse it.
- Card images are fetched on demand from Scryfall's image CDN and cached on disk.
- **Foils** show on the card images instead of in a badge: the app paints them on (`crates/foil`). What a printing's foil looks like (`Foiling` in `crates/core/src/model.rs`) comes from its `promo_types`, such as `surgefoil` or `galaxyfoil`; those that look alike share a look, and etched cards have their own. Scryfall's pictures of many special foils already show the pattern, such as the paw prints of `chocobotrackfoil`. Those are `Pictured`: no pattern is drawn on them, and the light plays on the one that's there. Of surge, halo and galaxy foils there are pictures of both kinds, and `Foiling::of_printing` tells them apart by set and year. Nothing in the data says which kind a picture is, so **look at the pictures when a new set has one of these**. GPUI has no shaders of ours nor blend modes, so the pixels are worked out on the CPU, a few milliseconds per card, never on the main thread. The crate is apart from the app so that it's optimized in development builds too. `LruImageCache` keeps the results with the other images (`crates/desktop/src/foil.rs`). Tables have no pictures and name the finish instead, and so does the collection's list, whose pictures are tiny.
- Mana and card symbols are Scryfall's SVGs, bundled in the desktop app (`crates/desktop/assets/mana`) so they show offline and without a delay. Card type symbols are from the Mana font (`crates/desktop/assets/types`).
- The set list (`/sets`, announced sets included) is imported along with the cards. `scrollrack sets` refreshes it alone, at most one request a day, to pick up new announcements. The Sets tab lays it out as a timeline (`crates/core/src/sets.rs`): upcoming sets first, then by year, with tokens, promos and other companions under their parent set. Each set has a page with every printing in it, in collector number order, and what they cost together on the marketplace picked in the settings (`sets::price`): each in the cheaper of its finishes, and in a tooltip also one of each card, as the rare versions make up most of the total.
- **Secret Lair drops** (`crates/core/src/drops.rs`) are on the timeline one by one, each with its own date and page. A switch on the tab hides them, and is remembered (`sets_drops`). Scryfall has them all in one set from 2019, so which card is from which drop comes from [MTGJSON](https://mtgjson.com)'s `SLD.json` (1 MB), downloaded by `scrollrack import` and `scrollrack sets` at most once a day into `card_drops`. Bonus cards, tokens and some others aren't assigned to a drop there. They are only on the page of the whole set, which stays. Drops aren't sets to search for: `s:sld` finds them all.

### Price history (read-only, local)

- Source: [MTGJSON](https://mtgjson.com) `AllPrices.json.xz` (the last 90 days of daily prices) and `csv/cardIdentifiers.csv.xz` (MTGJSON id → Scryfall id). xz rather than gzip: ~60 MB to download instead of ~165 MB, for about 2 s more decompression. Scryfall's bulk data only has today's prices.
- `scrollrack prices` downloads both (~60 MB, reused for the rest of the day) and merges them into the catalog's `price_history` table (`crates/core/src/prices`). A catalog import doesn't touch that table, and each run merges into it instead of replacing it, so running it every few weeks keeps the history going past 90 days. The desktop app does so every week, see above.
- Kept series match Scryfall's price fields: USD from TCGplayer, EUR from Cardmarket, TIX from Cardhoarder, retail only, per finish. They are stored compactly (one varint per day, delta-encoded); 90 days for the whole catalog is about 55 MB.
- An [open card](#open-card) in the desktop app draws the printing's history as an animated line chart with a series picker and hover readout.

### News (read-only, local)

- Source: the RSS or Atom feeds of MTGGoldfish, MTG Salvation, Star City Games, MTG Arena Zone and EDHREC (`crates/core/src/news`). Wizards has no feed, so the app links to its news page. EDHREC offers its feed publicly and its `robots.txt` allows it, but its terms rule out automated requests, so ask them before a public release. The terms of the other four sites are still to be reviewed by then.
- Only titles, links and dates are kept, in a JSON file in the cache directory, so the last headlines show offline. A site that can't be reached keeps the stories it had.
- The desktop app asks for news when its Home tab is looked at, at most once an hour, without an account and without sending anything about the user. Turned off in the [settings](#settings-page), no site is asked.

### Home tab

The desktop app opens on it, unless another tab is picked in the settings (`crates/desktop/src/home_view.rs`): the latest big set and the next ones (`sets::featured`), the latest decks, the news, friend requests, the collection's totals, and the week's biggest price changes among cards in the collection and in decks (`prices::changes`, as recent as the last `scrollrack prices`).

### Profile

The page of the signed-in account (`crates/desktop/src/profile_view.rs`): an avatar and a banner, its username, totals, decks, and the most valuable cards of the collection. It isn't a tab: the account button at the right of the title bar opens it, and the page has a button for the account dialog (syncing, devices, signing out). A profile belongs to an account, so signed out there's none, and the button leads to signing in.

- Both pictures are the art of a card, picked in a dialog that searches with the full syntax and suggests the user's own cards first (`crates/core/src/art`). Only the printing's id is stored, so there are no uploads to keep or moderate, and the artist is credited where the art is shown, as Scryfall asks.
- The server keeps them with the username (`Profile` in `crates/protocol`), so they are the same on every device. They are cached like the rest of [Social features](#social-features): the page shows offline, changing a picture needs a connection.
- Only the account itself sees them. Showing friends each other's profile is still to do.

### Open card

A card opens in the middle of the window, over the dimmed page (`crates/desktop/src/card_detail.rs`), in three columns: the list of its printings, its image, and the price, its history, the copies owned and what can be done with it. The rest (rules text, groups, friends who have it, legality) is behind "Rules & details", which takes the place of the last column. A card opened from a deck has a bar below for its place there.

- `Layout` works out all sizes from the window's, so that whole printings show and there's always page left to click on. Only the printings and the rules scroll, and in a very low window the last column.
- It's a modal dialog on the headless `Dialog` of `gpui-kit`, which looks after escape, clicks beside it and the focus. The app keeps it (`OpenCard` in `app.rs`) and closes it when the page changes.
- Scrolling over the image, the arrows below it, or the arrow keys go to the previous and next card. `Glide` moves the images along with a trackpad, and a spring takes them on when it's let go of, or by the notches of a wheel; the keys don't wait for any of it. The card changes as the images pass halfway, while what's beside them is faded out. For that the cards before and after are loaded ahead (`near`). The order is that of the page: every view that opens cards also lists them (`card_ids`, and `DeckEditor::listed` with the deck slots).
- The light on a foil follows the pointer over the image (`Shine` in `crates/desktop/src/foil.rs`), and goes back to where it is in lists when the pointer leaves. With reduced motion it stays there.

### Settings page

Opened with the gear in the title bar or cmd-, (ctrl-, outside macOS; `crates/desktop/src/settings_view.rs`): theme, accent color, motion, marketplace, the tab the app opens on, news, the format of new decks, how much room the downloaded card images take, with a button to clear them, and how old the cards and the price history of the [card data](#card-catalog-read-only-local) are, each with a button to update it, and a switch for doing so automatically. In an app that was installed, there's the same for [its own updates](#installing-and-updating). Everything takes effect at once.

- What's picked is a GPUI global, `Preferences` (`crates/desktop/src/preferences.rs`), which views read when they render and observe if they have to load something again. It's kept as [settings](#user-data-synced), so it's per device.
- The **accent** is one of six colors, or none, laid over the theme's own colors. The selected tab, buttons, checkboxes and charts have it. Lines and outlines get a darker shade where the color is too close to the background to be seen (3:1).
- The **marketplace** (`model::Marketplace`) is whose prices the app shows, sums, sorts and filters by: TCGplayer in USD or Cardmarket in EUR. Nothing is converted: a card without a price there has none. An open card links to the card on the marketplace. The CLI uses TCGplayer's.
- Cardmarket's foil prices (`cards.eur_foil`) came with catalog schema 7. A catalog from before that has to be updated before the app opens it, which the start screen does.

### User data (synced)

Collections, groups of cards, decks, deck lists, game history, settings. (Friends' collections and the profile are cached in the same file but kept apart; see [Social features](#social-features).)

User data lives in its own SQLite file (`user.sqlite`, next to the catalog by default; where that is depends on the build, see `crates/core/src/dirs.rs`), not in the catalog. Rebuilding or deleting the catalog never touches it, and sync only has to deal with this file. `db::open_user` opens it and attaches the catalog read-only as schema `catalog`. SQL names every table unqualified, so search and card lookups work on that connection too. The schema and its conventions are documented on `USER_SCHEMA_V1` in `crates/core/src/db.rs`.

- **Decks** (`decks`, `deck_cards`): one row per deck, board (main, sideboard, commander, companion, maybe), printing and finish, so foil and nonfoil copies of a card can be side by side. The finish counts for the price, not for legality. A deck's description is its **primer** (`decks/primer.rs`): Markdown in which `[[Card Name]]` links to the card. Its **banner**, the art behind the deck's header and on its tile, is picked like the [profile](#profile)'s and kept as a printing's id; without a pick it's the commander's art, or the main deck's most numerous card's (`decks::banner`). Dragging it moves the part of the art that shows, kept as a position until other art is picked. With an account, a deck is private or [public](#social-features).
- **Deck views** (`decks/arrange.rs`; `crates/desktop/src/deck_editor`): a deck shows as a table, stacks or a grid. The main deck is grouped (type, category, mana value, color, rarity, set, or not), and every board sorted. How is a setting, the same for all decks.
- **Categories** (`decks/categories.rs`, `deck_categories`): what each card is in a deck for, in the user's own words, such as *Ramp* or *Removal*. They're given in a card's menu, from the bar below an open card, or with `scrollrack deck categorize`.
  - They belong to the card in that deck, whatever its printing, finish or board, and are kept for when a card that left comes back. A card can have up to 20, of up to 40 characters.
  - A category exists as long as a card has it. Names that differ only in case are the same one, and a name has none of the characters that deck sites put around them (`category.rs`). Renaming one to the name of another merges them.
  - Grouped by category, a card with several is in each of them, counted once in the deck's total. Those without any come after, and then lands without any, apart. Someone else's deck that has no categories is grouped by type instead.
  - The menu offers the deck's own, then those of the user's other decks and a few usual ones. Nothing is categorized by itself.
- **Prices** (`decks/price.rs`): the deck's total on the picked marketplace without the maybeboard, and in the tooltip beside it the sideboard's part, the total without basic lands, with every card's cheapest playable printing, and of the copies that aren't in the collection. *Use cheapest printings…* in the deck's menu, or `scrollrack deck cheapest`, changes every card to that printing, on all boards (`decks::use_cheapest_printings`); cards that already cost as little keep theirs.
- **Tokens** (`decks/tokens.rs`): what the deck's cards make or use, from the related cards Scryfall lists for each printing. The import keeps those that are tokens, emblems, dungeons or markers in the catalog's `card_tokens`; catalogs from before that get them with the next update.
- **Collection** (`collection_cards`): one row per printing, finish, condition and language. The page (`crates/desktop/src/collection_view`) is a list, a table or a grid; the setting for friends' collections is apart from the user's own.
- **Groups** (`card_groups`, `group_cards`): the user's own lists of cards, such as binders, a wishlist or cards to sell. A row in one is identified like a collection row and has its own quantity, and a card can be in several groups. A group's kind, picked when it's made, says what its cards are:
  - `owned`: copies in the collection. A group never holds more of them than the collection does; copies that leave the collection leave its groups (`groups::trim`, called by every collection write). A list imported into one takes copies from the collection and reports what it lacks, or adds new cards to both (`groups::import_text`).
  - `wanted`: cards to get. They are independent of the collection and don't count in its totals.
- **Settings** (`crates/core/src/settings.rs`): small values by name in `user_meta`, such as how decks show their cards and what's picked on the [settings page](#settings-page). Not synced: they are about this device.
- **Text formats** (`crates/core/src/decklist`): Arena and MTGO lists and CSV, import and export, with names resolved against the catalog. Which one a list is in is told from the list.
  - CSV columns are found by their header (`decklist/csv.rs`), so files from Moxfield, Archidekt, ManaBox, Deckbox, Dragon Shield, Delver Lens, TCGplayer and MTGO work without picking one. A Scryfall id wins over the set and number, and those over the name. Condition and language go to the collection. The export has every one of these columns, so importing it again gives the same piles.
  - A deck's categories are read from lists with Archidekt's `[Ramp,Removal]` or Moxfield's `#Ramp`, and from a CSV column. Arena and MTGO lists have no place for them, so there are two more ways to copy a deck that has any, for those two sites. We found no official description of Moxfield's tags. `#!`, which seems to mark those that all of one's decks share, is read but never written.
- **Deck links** (`crates/core/src/deck_sites`): a deck can be imported from its page on Archidekt or Scryfall, from Archidekt with its categories. Both answer without a key, but neither documents it for this use, and Archidekt's terms rule out automated requests although its team has called reading the API open; review them before a public release. Moxfield, TappedOut, Deckstats and MTGGoldfish refuse programs, so the app doesn't try and says to export the deck there instead.
- **Shopping** (`decks/shopping.rs`): the copies a deck needs that aren't in the collection, in any printing. TCGplayer opens with the list filled in, from the link. Cardmarket has nothing like it, so the list is copied to paste into a wants list. The maybeboard is left out, and basic lands are unless asked for.
- **Decks to build** (`crates/core/src/buildable`): popular Commander decks from Archidekt, by how much of each is in the collection or in one group, such as a box of bulk. *Find decks to build* on the Decks page, or `scrollrack deck find`.
  - Archidekt can't be asked for decks with a whole list of cards, only with one, and reading a deck takes a request. So a search asks for the most viewed decks with each of six cards, and estimates from what the lists say which ones are worth reading (`odds.rs`): their colors and tags, how much of that the pool has, and for how many of the cards they came up. It reads every deck that promises at least 65% of what the best one so far does: some 50 of 240 for a collection of 400 different cards, and 120 of 530 for one of 1,500.
  - The six are cards decks are made around and that the pool has others for. The next search goes on with other ones. Any commander will do, unless one is picked; the menu has those in the pool.
  - What a search finds is for the cards it was made with: the collection's and each group's decks are apart. When a few cards change, the percentages follow. Once more than a tenth have come or gone (and more than ten), the decks aren't shown until the next search, which counts the ones that still promise enough without reading them again.
  - Decks go by the percentage of their cards in the pool, plus 5 for every ten times as popular they are. Popularity is the views, with each like and comment worth a thousand; lists don't say the likes, so those only count once a deck was read.
  - The percentage counts copies, in any printing, and leaves out basic lands. Decks that aren't legal, or have a card the catalog doesn't know, aren't shown.
  - Only the names of the cards that are looked for are sent. The comparison is made on the device, so it's up to date with the collection and works offline for decks that were read before.
  - Decks are kept for 30 days in `archidekt.sqlite`, next to the user database. It's only a cache: it isn't synced and can be deleted.
  - Archidekt limits how often it's asked: one request a second, a list every eight, and none for five minutes after it says it's too much. What's said about its terms under deck links goes for this even more.
- **Combos** (`crates/core/src/combos`): those in a deck, and the cards that would add more, from [Commander Spellbook](https://commanderspellbook.com). The *Combos* pane of a deck, or `scrollrack combos` and then `scrollrack deck combos`.
  - The site publishes everything as one file for programs to read (36 MB to download), and asks for that to be used rather than its API for bulk needs. So decks are compared on the device: it works offline, follows every change to a deck, and sends nothing about it.
  - What's needed of it, some 50 MB for 140,000 combos, is kept in `spellbook.sqlite`, next to the user database. It's only a cache: it isn't synced and can be deleted. It's downloaded when the user asks for it, and again only if there's a newer one (by its `ETag`).
  - The main deck, commanders and companion count. A combo one card away is only shown if it's legal in the deck's format and within its commander's colors (without one, the colors in the deck).
  - Some combos need any card of a kind, given as a Scryfall query, which is run on the deck's cards. Where there's no query, or one by Scryfall's tags (`otag:`), which the catalog doesn't have, the app says what to check for.
  - They ask to be credited with a link, which the pane and the CLI have.
- **Legality** (`crates/core/src/legality`): per-format construction rules (deck and sideboard size, copy limits, commander and color identity) plus each card's legality from the catalog.
- **Brackets** (`crates/core/src/bracket`): an estimate of a Commander deck's bracket, by [those of December 14, 2026](https://magic.wizards.com/en/news/announcements/commander-brackets-beta-update-december-14-2026) (Exhibition, Battlecruiser, Clash, High-Power, Unlimited). Beside the deck, or `scrollrack deck bracket`.
  - It's the lowest bracket whose limits the deck keeps, with what puts it there. How a deck is meant to play can put it higher, which cards can't tell. The first two have the same limits, so the estimate is never Exhibition.
  - Counted are game changers, those of them that are permanent fast mana, extra-turn cards, two-card combos that make a loop, a lock or a win, and mass land denial, by a card or by such a combo.
  - Game changers come from the catalog, so a list that changes takes a new import. Fast mana and mass land denial are lists in the code, as Scryfall's data has neither; extra turns are found by the rules text. Combos are Commander Spellbook's, and only count once they were downloaded.
  - A deck's bracket can be picked instead, which is the only way to Exhibition: from the menu beside the estimate, or with `scrollrack deck bracket DECK 1`. It's kept with the deck (`decks.bracket`, null for the estimate), synced like its name, and shown to those who see a public deck.
  - A picked bracket can be higher than the estimate: that's how the deck is meant to play. If the deck has more than the bracket allows (`Estimate::too_much_for`), the app asks before it's picked, and marks it wherever the deck is opened. That's worked out from the cards each time, so it also shows once cards are added later, or on others' decks.
  - The brackets are a beta. When they change, `Bracket::allows` and those lists have to.

Rules that sync relies on:

- IDs are generated on the client (UUIDv7 or ULID), never auto-increment.
- Every row has `created_at` and `updated_at`.
- Deletes are soft (`deleted_at`).
- Cards are referenced by Scryfall ID (a specific printing) and/or oracle ID (the card regardless of printing).

## Sync design

Works in the core, CLI and desktop app; ready to deploy on Railway ([DEPLOYING.md](DEPLOYING.md)), not hosted yet. The reasoning, rollout and open work are in [SYNC_PLAN.md](SYNC_PLAN.md). Code: `crates/core/src/sync` (client), `crates/server`, and `crates/protocol` (the messages and rules both share).

- **No queue.** The user database keeps a copy of the server's state as last seen, the *base* (`sync_*` tables). What has to be sent is the difference between it and the local tables, so writes need no bookkeeping.
- **One round:** `POST /v1/sync` sends a batch of changes and a cursor. In one transaction the server applies the batch and returns every row changed since the cursor. Batches have an id and are applied at most once, so a lost answer is simply retried.
- **Merging:** collection changes are differences that add up. Decks and groups, the cards in them, and the categories of a deck's cards are last write wins, by order of arrival. A deleted deck or group stays deleted. This only holds for a user's own data, not for trades (see below).
- **Identity:** a slot is identified by what it is (printing, finish, condition, language; or deck, board, printing, finish; in a group, the group too), because two offline devices can each create a row for it. Slot row ids never leave the device.
- **Accounts:** signing in is optional, and signed out the app makes no account requests. The first sign-in backs up the user database, keeps the decks and groups of both sides, and asks what to do if both have a collection. Signing out keeps all data.
- **Several programs, one database:** the CLI and the desktop app can share the user database. A sync (all its rounds), signing in, signing out and deleting the account each hold an advisory lock on `<database>.sync-lock` from start to end; whoever finds it taken waits up to 15 seconds, then gives up with "another sync is running" (the desktop app tries again later, off the UI thread). Each round is also tied to the sign-in it began with and refused if that changed.
- **Server:** no state outside Postgres, rate limits included, so instances can come and go. It knows nothing about cards. Every query is scoped by the user of the session. Accounts have storage limits, and emails a daily cap, as registration is open.
- **Restores:** the server has an *epoch* that changes when it's restored from a backup. Devices then fetch everything again and resend what the server lost, so a restore neither doubles nor silently drops data.
- **Account data:** users can export what the server keeps and delete their account, which removes all of its rows.

## Social features

They all need an account and build on sync. Friends (step 5) and public decks work in the core, CLI and desktop app; trades (step 6) are planned. Code: `crates/server/src/friends.rs`, `crates/core/src/friends` (client), `crates/cli/src/friends.rs`, `crates/desktop/src/friends*.rs`; the endpoints and rules are documented in `crates/protocol`.

**Friends:**

- People find each other by a **username** (3 to 20 of `a-z`, `0-9`, `_`, starting with a letter, case-insensitive), never by email. Only someone with a username can send requests. It can be changed, not removed. The desktop app requires one: it asks as the last step of signing in, and again after a sync as long as the account has none. The only way around it is signing out.
- Friend requests are accepted, declined or cancelled. Asking someone who already asked you makes you friends at once. Removing and declining are idempotent, so retries are harmless.
- **Blocking** ends the friendship and drops requests both ways. The blocked person isn't told: their new requests look sent to them and never reach you, and unblocking drops them rather than surfacing them.
- A friend's collection is read-only, and visible only if its owner allows it (*Share my collection and groups*: off by default, one setting for all friends). Its groups are part of it, wishlists included. Decks aren't: each is made public on its own, see below.
- The server enforces who can see what; clients are never trusted to filter. Every read of a friend's collection checks friendship and visibility, and any refusal is the same "not found".
- A friend's collection is read like a sync without a batch: collection and group rows above a cursor, paged, removals as quantity 0. `GET /v1/social` says each shared collection's latest version, so a refresh only downloads collections that changed.
- Friends' data is stored locally apart from the user's own (`friend_*` tables in `user.sqlite`), so it never mixes into their collection, works offline, and can be searched with the full syntax. It is deleted when access ends: unfriended, blocked, made private, account deleted, or this device signed out or into another account.
- The desktop app refreshes friends after every sync, when the Friends tab opens and after each action. An open card shows which friends have it.
- **Locks on the server:** changes between two people take a transaction-level advisory lock per account, in key order, so mutual requests, limits and block-versus-accept can't race; they leave the users' rows alone, so they don't wait for syncs (which now lock the user's row `FOR NO KEY UPDATE`). Account deletion removes friend rows itself, in one fixed order, before the cascade, so two friends deleting at once can't deadlock.
- Limits: 1,000 friends, 200 unanswered requests sent, 10,000 blocks, and 100 request attempts a day (counted whether or not the name exists, so usernames can't be probed fast).

**Public decks** (`crates/server/src/decks.rs`, `crates/desktop/src/public_view.rs`, `deck_editor/social.rs` and `comments.rs`):

- A deck is private until its owner makes it public, from the top of its page or with `scrollrack deck publish`. That's a field of the deck, synced like its name, so it takes effect with the next sync. Copies of a deck, imported ones and those brought into another account start out private.
- **Who sees it:** everyone signed in, with its cards and their categories, primer, banner and bracket, under its owner's username. It isn't shown while the owner has no username, nor to anyone the owner blocked or who blocked the owner. Every refusal is the same "not found". There's no link for people without an account.
- **Views** count each person once a day, and never the owner. The owner sees how many, not who.
- **Likes:** one per person, not on one's own decks. Only their number is told.
- **Comments** are plain text of up to 2,000 characters, under the writer's username, 200 a day. The writer and the deck's owner can delete them. A comment is hidden from everyone if the deck's owner blocks its writer, and from a reader who blocks them. The app sends each with an id it keeps when trying again, so a lost answer doesn't post it twice.
- Making a deck private hides it at once and keeps its views, likes and comments, for if it's public again. It also keeps its place among the newest, so switching back and forth doesn't move it up. Deleting the deck or the account deletes them, and deleting an account also deletes what it liked and wrote elsewhere.
- The numbers of one's own public decks come with `GET /v1/social`, so they're kept for offline. Other people's decks and all comments are only looked at online. A copy can be saved as one's own.
- Nobody moderates: there's no way yet to report a deck or a comment. That's needed before registration opens to strangers.

**Trades:**

- Have and want lists, matched against friends' collections.
- A trade is a proposal that the other person accepts, declines or counters.
- Trades are shared state between two people, so last write wins is not safe. The server decides each change of state, and answering a proposal needs a connection.
- Both collections are updated only after both people confirm that the cards changed hands.
- Out of scope: payments, shipping and trading with strangers.

## Installing and updating

The desktop app is packaged with [Velopack](https://docs.velopack.io): an installer on Windows, a universal app on macOS, an AppImage on Linux. It gets new versions from the repository's releases on GitHub (`crates/desktop/src/updates.rs`). The reasons and what's still open are in [UPDATES_PLAN.md](UPDATES_PLAN.md), how to release in [DEPLOYING.md](DEPLOYING.md#releasing-the-app).

- **Only what was installed updates itself.** Other builds (`cargo run`, `tools/bundle-macos.sh`) have no updater and contact nobody.
- **When:** it looks for a version 15 seconds after the start and then once a day, or after an hour if that failed, and downloads it in the background. Failures only show in the [settings](#settings-page), where this can be turned off. It sends nothing about the user or their data, and doesn't use GitHub's API, which refuses addresses that many people share.
- **Nothing restarts on its own.** A button in the title bar restarts into the new version, with everything saved first. Otherwise it's installed when the app is next opened. Neither happens while a second copy of the app is open, as on Windows that would be closed for it: each copy holds a shared lock on `app-lock`, in the folder the data is in by default, and only one at a time looks for the others (`app-lock.looking`).
- **Too old to sync:** if the account server refuses this version, the app looks for a new one at once, and offers it where it says so.
- **The user database is copied before it's migrated** (`crates/core/src/backup.rs`), to `user-before-update-<ms>.sqlite` next to it; the last 3 are kept. Without a copy, on a full disk for example, nothing is migrated and the app says why. If the database can't be opened, that screen can still check for updates.
- **The sign-in token is in a file in Mac releases,** readable only by the user. They have no certificate from Apple, so each version looks like another app to the keychain, which would ask for a password. Builds that use the keychain look for that file first.
- **The pack ID is `dev.scrollrack.desktop`** and can't change. It must never be `scrollrack`: on Windows, uninstalling deletes the folder of that name, and the user's data is in `%LOCALAPPDATA%\scrollrack`.

## Repository layout (`ffi` and `apps` are planned)

```
crates/
  core/      domain logic, SQLite, search, sync client
  cli/       dev tool: import bulk data, run searches
  desktop/   GPUI app
  foil/      paints foils on card images
  ffi/       UniFFI bindings for mobile
  protocol/  messages between the app and the account server
  server/    account and sync server
apps/
  ios/       SwiftUI app (Xcode project)
  android/   Compose app
docs/
```

## Roadmap

1. **Core + CLI.** *Done.* Import Scryfall bulk data into SQLite. Search parser and query engine.
2. **GPUI shell.** Search box, results grid, card detail view, image cache. *Done.*
3. **Decks and collection.** Data model, groups (binders, wishlists), format legality, import/export as Arena, MTGO and CSV lists, import from deck links, shopping lists. *Done (core, CLI, desktop).*
4. **Accounts and sync.** Optional sign-in, sync server, CLI and desktop support, account deletion and export, recovery from backups: *done*. Deploying on Railway: to do (see [DEPLOYING.md](DEPLOYING.md)).
5. **Friends.** Usernames, friend requests, blocking, collection visibility, read-only copies of friends' collections (core, CLI, desktop): *done*.
6. **Trades.** Have and want lists, matching with friends, trade proposals.
7. **iOS.** UniFFI bindings; SwiftUI app with search, decks, collection, friends, trades and a life counter.
8. **Extras.** Prices (price history: *done*, from MTGJSON), game tracking, [card scanning](SCANNER_PLAN.md) (Mac experiments, then on-device recognition on iOS), Android.

Planned follow-up to step 3 — [Discover decks](DECK_DISCOVERY_PLAN.md) matches a collection or bulk box against decklists offline and estimates the cost of missing copies.

## Legal

- **Scryfall:** use bulk data, respect their rate limits and image guidelines, and don't charge for access to their data.
- **Wizards of the Coast Fan Content Policy:** limits monetisation of anything that uses card names and images. Read it before considering any paid features.
