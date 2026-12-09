# Architecture

An MTG companion app for desktop and mobile. Solo hobby project, no release pressure, so the design favors native quality and learning over shipping speed.

## Principles

1. **Local-first.** Every feature works offline. The device's SQLite database is what the UI reads from; the network only syncs it.
2. **One core, many shells.** All domain logic lives in a shared Rust core. UIs are thin native layers on top.
3. **Postgres is the source of truth** for user data. The card catalog comes from Scryfall and is not user data.
4. **Sync comes last.** The app must be useful on a single device before sync exists. The data model is sync-ready from day one so sync can be added without restructuring.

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
                         sync (user data only)
                                       ▼
   Postgres ──logical replication──▶ Electric ──HTTP shapes──▶ clients (reads)
       ▲
       └──── API server (writes) ◀── pending_mutations queue ◀── clients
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
| Sync (reads) | ElectricSQL shapes over HTTP | Custom Rust client writes shapes into SQLite |
| Sync (writes) | Own API server (Rust, e.g. Axum) | Validates and applies mutations to Postgres |

### Rejected options

- **Zero, TanStack DB, Replicache:** their clients are JS/TS only, so they don't work with a Rust core or native UIs. Replicache is also in maintenance mode.
- **Convex:** a good product, but it replaces Postgres instead of sitting on top of it, and it would be a second backend. Its sync is not offline-first.
- **MySQL:** the sync engines are built on Postgres logical replication, and Postgres's `jsonb`, arrays, `pg_trgm` and full-text search suit card data.
- **Live multiplayer features** (shared life counter, drafts, trade sessions): out of scope for now.

## Data

### Card catalog (read-only, local)

- Source: [Scryfall bulk data](https://scryfall.com/docs/api/bulk-data), not the per-request API.
- Imported into local SQLite on each device and refreshed periodically. Not synced through Postgres.
- Searchable fully offline with Scryfall's full search syntax, e.g. `t:creature c:g cmc<=3 o:"draw a card"`. Some results still differ slightly from scryfall.com; see [SEARCH_PARITY.md](SEARCH_PARITY.md).
- Card images are fetched on demand from Scryfall's image CDN and cached on disk.

### User data (synced)

Collections, decks, deck lists, game history, settings.

User data lives in its own SQLite file (`user.sqlite`, next to the catalog by default), not in the catalog. Rebuilding or deleting the catalog never touches it, and sync only has to deal with this file. `db::open_user` opens it and attaches the catalog read-only as schema `catalog`. SQL names every table unqualified, so search and card lookups work on that connection too. The schema and its conventions are documented on `USER_SCHEMA_V1` in `crates/core/src/db.rs`.

- **Decks** (`decks`, `deck_cards`): one row per deck, board (main, sideboard, commander, companion, maybe) and printing.
- **Collection** (`collection_cards`): one row per printing, finish, condition and language.
- **Text formats** (`crates/core/src/decklist`): Arena and MTGO deck lists, import and export, with names resolved against the catalog.
- **Legality** (`crates/core/src/legality`): per-format construction rules (deck and sideboard size, copy limits, commander and color identity) plus each card's legality from the catalog.

There is no `pending_mutations` queue yet (that's step 5). Every write already goes through a core function, so the queue can be added in one place.

Rules that make sync possible later:

- IDs are generated on the client (UUIDv7 or ULID), never auto-increment.
- Every row has `created_at` and `updated_at`.
- Deletes are soft (`deleted_at`).
- Cards are referenced by Scryfall ID (a specific printing) and/or oracle ID (the card regardless of printing).

## Sync design

**Reads:** Electric streams Postgres tables to clients as shapes, filtered per user. Shapes are plain HTTP with offsets, so the Rust core implements a small client that applies changes to local SQLite and remembers its offset per shape.

**Writes (optimistic):**

1. The UI calls a core function, e.g. `add_card_to_deck`.
2. The core writes to local SQLite right away and appends a row to `pending_mutations`.
3. A background task sends pending mutations to the API server in order.
4. The server validates and applies them to Postgres. The change then comes back to every device through Electric.
5. When the server confirms a mutation, it is removed from the queue. If the server rejects it, the core rolls back the local change and tells the UI.

Conflicts are rare (one user, a few devices). Last write wins per row is acceptable to start.

## Repository layout (planned; `core`, `cli` and `desktop` exist)

```
crates/
  core/      domain logic, SQLite, search, sync client
  cli/       dev tool: import bulk data, run searches
  desktop/   GPUI app
  ffi/       UniFFI bindings for mobile
  server/    write API
apps/
  ios/       SwiftUI app (Xcode project)
  android/   Compose app
docs/
```

## Roadmap

1. **Core + CLI.** *Done.* Import Scryfall bulk data into SQLite. Search parser and query engine.
2. **GPUI shell.** Search box, results grid, card detail view, image cache. *Done.*
3. **Decks and collection.** Data model, format legality, import/export in Arena and MTGO text formats. *Done (core, CLI, desktop).*
4. **iOS.** UniFFI bindings; SwiftUI app with search, decks and a life counter.
5. **Sync.** Postgres schema, Electric, write API, Rust shape client, mutation queue.
6. **Extras.** Prices, game tracking, card scanning (Vision on iOS), Android.

## Legal

- **Scryfall:** use bulk data, respect their rate limits and image guidelines, and don't charge for access to their data.
- **Wizards of the Coast Fan Content Policy:** limits monetisation of anything that uses card names and images. Read it before considering any paid features.
