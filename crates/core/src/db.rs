//! SQLite connection setup and schema migrations.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use crate::backup;
use crate::model::text;

/// One schema or data upgrade step.
enum Migration {
    Sql(&'static str),
    /// Recompute every `name_folded` from its `name` with the current
    /// [`text::fold`], exactly what a re-import would store.
    Refold,
}

/// Applied in order; `PRAGMA user_version` counts how many have run.
/// Append only.
const MIGRATIONS: &[Migration] = &[
    Migration::Sql(SCHEMA_V1),
    // `fold` now keeps only letters and digits.
    Migration::Refold,
    Migration::Sql(SCHEMA_V3),
    Migration::Sql(SCHEMA_V4),
    Migration::Sql(SCHEMA_V5),
    Migration::Sql(SCHEMA_V6),
    Migration::Sql(SCHEMA_V7),
    Migration::Sql(SCHEMA_V8),
];

/// In the name of the imported file after an upgrade: what's new in the schema
/// takes an import to fill, even of the same file. The kind of file is kept.
const OUTDATED: &str = "outdated";

/// Why the user database is copied before it's migrated, in the copy's name.
const UPDATE: &str = "update";
/// Copies kept of the user database from before its last migrations.
const USER_BACKUPS: usize = 3;

/// How long to wait for another process that's migrating the user database. The
/// copy it makes first can take a while on a slow disk.
const MIGRATION_WAIT: Duration = Duration::from_secs(60);
/// What `rusqlite` waits for any other lock.
const USUAL_WAIT: Duration = Duration::from_secs(5);

/// Schema version of a fully migrated database.
pub const SCHEMA_VERSION: usize = MIGRATIONS.len();

/// Card catalog schema. One row in `cards` per Scryfall printing
/// (from the `default_cards` bulk file). The catalog is rebuilt from Scryfall
/// on every import, so it holds no user data.
///
/// Conventions (the importer writes them, search relies on them):
/// - Colors are bitmasks, see [`crate::model::color`]. For multi-faced cards,
///   `cards.colors` is the union of the faces' colors. When Scryfall omits a
///   face's colors (split, adventure, flip, prepare), they are derived from
///   the face's mana cost; a face with no cost gets the card's colors.
/// - For multi-faced cards, top-level `mana_cost` joins the faces' non-empty
///   costs with `" // "`, `oracle_text` joins non-empty face texts with
///   `"\n//\n"`, and `type_line` uses Scryfall's combined value. Missing
///   top-level `cmc`, `power`, `toughness`, `loyalty`, `defense` and
///   `oracle_id` fall back to the first face. Per-face data is in `card_faces`.
/// - `name_folded` columns hold [`crate::model::text::fold`] of the name, for
///   accent- and case-insensitive name search.
/// - `set_code` is lowercase.
/// - `keywords` is a JSON array of strings.
/// - Legalities are three bitmasks over [`crate::model::format::ALL`]:
///   `legal_formats` (status `legal`), `banned_formats`, `restricted_formats`.
///   A format in none of them is `not_legal`. Unknown formats are dropped.
/// - Image URLs live in `card_images` (front face) and `card_faces`, keeping
///   `cards` rows small so full scans during search stay cheap.
const SCHEMA_V1: &str = r#"
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE cards (
    id                 TEXT PRIMARY KEY,
    oracle_id          TEXT,
    name               TEXT NOT NULL,
    name_folded        TEXT NOT NULL,
    lang               TEXT NOT NULL,
    layout             TEXT NOT NULL,
    mana_cost          TEXT,
    cmc                REAL NOT NULL DEFAULT 0,
    type_line          TEXT,
    oracle_text        TEXT,
    power              TEXT,
    toughness          TEXT,
    loyalty            TEXT,
    defense            TEXT,
    colors             INTEGER NOT NULL DEFAULT 0,
    color_identity     INTEGER NOT NULL DEFAULT 0,
    keywords           TEXT NOT NULL DEFAULT '[]',
    legal_formats      INTEGER NOT NULL DEFAULT 0,
    banned_formats     INTEGER NOT NULL DEFAULT 0,
    restricted_formats INTEGER NOT NULL DEFAULT 0,
    set_code           TEXT NOT NULL,
    set_name           TEXT NOT NULL,
    collector_number   TEXT NOT NULL,
    rarity             TEXT NOT NULL,
    released_at        TEXT NOT NULL,
    artist             TEXT,
    digital            INTEGER NOT NULL DEFAULT 0,
    usd                REAL,
    usd_foil           REAL,
    eur                REAL,
    tix                REAL,
    edhrec_rank        INTEGER
);

CREATE INDEX cards_oracle_id   ON cards (oracle_id);
CREATE INDEX cards_name_folded ON cards (name_folded);
CREATE INDEX cards_set         ON cards (set_code, collector_number);
CREATE INDEX cards_released_at ON cards (released_at);

CREATE TABLE card_images (
    card_id  TEXT PRIMARY KEY REFERENCES cards (id) ON DELETE CASCADE,
    small    TEXT,
    normal   TEXT,
    large    TEXT,
    art_crop TEXT
);

CREATE TABLE card_faces (
    card_id        TEXT NOT NULL REFERENCES cards (id) ON DELETE CASCADE,
    face_index     INTEGER NOT NULL,
    name           TEXT NOT NULL,
    name_folded    TEXT NOT NULL,
    mana_cost      TEXT,
    type_line      TEXT,
    oracle_text    TEXT,
    power          TEXT,
    toughness      TEXT,
    loyalty        TEXT,
    defense        TEXT,
    colors         INTEGER NOT NULL DEFAULT 0,
    image_normal   TEXT,
    image_large    TEXT,
    image_art_crop TEXT,
    PRIMARY KEY (card_id, face_index)
) WITHOUT ROWID;
"#;

/// Everything else Scryfall search needs, so the whole query syntax can run
/// offline. Added columns default to "unknown/none" until the next import
/// fills them; searches on them then match nothing rather than failing.
///
/// Conventions, in addition to [`SCHEMA_V1`]'s:
/// - `oracle_text` (V1) is Scryfall's full text, reminder text included; it
///   backs `fo:`. `oracle_text_plain` is the same with parenthesized reminder
///   text removed; it backs `o:`. Multi-faced cards join faces like V1.
/// - `flavor_text` joins non-empty face flavor texts with `"\n//\n"`.
/// - `frame_effects`, `finishes`, `games`, `promo_types` are JSON arrays of
///   Scryfall's lowercase strings, like `keywords`.
/// - `produced_mana` is a [`crate::model::color`] bitmask plus
///   [`crate::model::color::C`] for `{C}`.
/// - `color_indicator` is a color bitmask, NULL when the card has none (on the
///   card or any face).
/// - Booleans are 0/1. `artist_count` is the number of distinct artists.
/// - `meld_role` is `'meld_part'` or `'meld_result'` (from `all_parts`), else NULL.
/// - `is_default` is 1 for printings in Scryfall's default search universe
///   (what the `default_cards` bulk file contains: English, or the printed
///   language if the card was never printed in English). An `all_cards`
///   import also stores the other languages with `is_default = 0`.
/// - `new_*` are 1 when this printing is the first of its Oracle card (by
///   `released_at`, then set and collector number) with that rarity,
///   illustration, artist, flavor text, frame or language. Computed after
///   import across the whole catalog.
/// - `oracle_stats` holds per-Oracle-card counts over default printings,
///   computed after import. `sets` comes from Scryfall's `/sets` endpoint and
///   may be empty (then `b:` and `g:` match nothing).
const SCHEMA_V3: &str = r#"
ALTER TABLE cards ADD COLUMN oracle_text_plain TEXT;
ALTER TABLE cards ADD COLUMN flavor_text       TEXT;
ALTER TABLE cards ADD COLUMN watermark         TEXT;
ALTER TABLE cards ADD COLUMN frame             TEXT NOT NULL DEFAULT '';
ALTER TABLE cards ADD COLUMN frame_effects     TEXT NOT NULL DEFAULT '[]';
ALTER TABLE cards ADD COLUMN border_color      TEXT NOT NULL DEFAULT '';
ALTER TABLE cards ADD COLUMN security_stamp    TEXT;
ALTER TABLE cards ADD COLUMN finishes          TEXT NOT NULL DEFAULT '[]';
ALTER TABLE cards ADD COLUMN games             TEXT NOT NULL DEFAULT '[]';
ALTER TABLE cards ADD COLUMN promo_types       TEXT NOT NULL DEFAULT '[]';
ALTER TABLE cards ADD COLUMN produced_mana     INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN color_indicator   INTEGER;
ALTER TABLE cards ADD COLUMN set_type          TEXT NOT NULL DEFAULT '';
ALTER TABLE cards ADD COLUMN full_art          INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN textless          INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN oversized         INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN highres_image     INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN promo             INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN reprint           INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN reserved          INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN game_changer      INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN booster           INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN story_spotlight   INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN variation         INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN content_warning   INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN illustration_id   TEXT;
ALTER TABLE cards ADD COLUMN artist_count      INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN penny_rank        INTEGER;
ALTER TABLE cards ADD COLUMN preview_source    TEXT;
ALTER TABLE cards ADD COLUMN previewed_at      TEXT;
ALTER TABLE cards ADD COLUMN image_updated_at  TEXT;
ALTER TABLE cards ADD COLUMN meld_role         TEXT;
ALTER TABLE cards ADD COLUMN is_default        INTEGER NOT NULL DEFAULT 1;
ALTER TABLE cards ADD COLUMN new_rarity        INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN new_art           INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN new_artist        INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN new_flavor        INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN new_frame         INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cards ADD COLUMN new_language      INTEGER NOT NULL DEFAULT 0;

ALTER TABLE card_faces ADD COLUMN oracle_text_plain TEXT;
ALTER TABLE card_faces ADD COLUMN flavor_text       TEXT;
ALTER TABLE card_faces ADD COLUMN artist            TEXT;
ALTER TABLE card_faces ADD COLUMN watermark         TEXT;
ALTER TABLE card_faces ADD COLUMN color_indicator   INTEGER;

CREATE INDEX cards_illustration ON cards (illustration_id);

CREATE TABLE oracle_stats (
    oracle_id     TEXT PRIMARY KEY,
    prints        INTEGER NOT NULL,
    paper_prints  INTEGER NOT NULL,
    sets          INTEGER NOT NULL,
    paper_sets    INTEGER NOT NULL,
    illustrations INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE sets (
    code            TEXT PRIMARY KEY,  -- lowercase
    name            TEXT NOT NULL,
    set_type        TEXT NOT NULL,
    released_at     TEXT,              -- YYYY-MM-DD
    block_code      TEXT,              -- lowercase
    parent_set_code TEXT,              -- lowercase
    digital         INTEGER NOT NULL DEFAULT 0,
    card_count      INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
"#;

/// Price history, from MTGJSON (see [`crate::prices`]). Not touched by a
/// catalog import, so history accumulates across imports; keyed by Scryfall
/// printing id, which is stable.
///
/// One row per printing, currency and finish. `prices` packs one price per
/// day starting at `first_day` (days since 1970-01-01), in cents
/// (hundredths of a ticket for `tix`): one LEB128 varint per day, `0` for a
/// day without a price, otherwise `zigzag(cents - previous price) + 1`.
/// Prices rarely move much day to day, so most days take one byte.
const SCHEMA_V4: &str = r#"
CREATE TABLE price_history (
    card_id   TEXT    NOT NULL,  -- Scryfall printing id
    currency  TEXT    NOT NULL,  -- usd | eur | tix
    finish    TEXT    NOT NULL,  -- nonfoil | foil | etched
    first_day INTEGER NOT NULL,
    prices    BLOB    NOT NULL,
    PRIMARY KEY (card_id, currency, finish)
) WITHOUT ROWID;
"#;

/// Set symbols. Empty until the set list is imported again
/// ([`crate::catalog::import_sets`]).
const SCHEMA_V5: &str = r#"
ALTER TABLE sets ADD COLUMN icon_svg_uri TEXT;
"#;

/// The tokens each printing goes with, and the emblems, dungeons and markers
/// (see [`crate::decks::tokens`]): both ids are printings', and the token's may
/// not be in `cards`. Empty until the cards are imported again.
const SCHEMA_V6: &str = r#"
CREATE TABLE card_tokens (
    card_id  TEXT NOT NULL REFERENCES cards (id) ON DELETE CASCADE,
    token_id TEXT NOT NULL,
    PRIMARY KEY (card_id, token_id)
) WITHOUT ROWID;
"#;

/// Foil prices on Cardmarket. Unknown until the cards are imported again.
const SCHEMA_V7: &str = r#"
ALTER TABLE cards ADD COLUMN eur_foil REAL;
"#;

/// Which Secret Lair drop a printing is from, see [`crate::drops`]. Like the
/// price history it's from MTGJSON and not touched by a card import, so an id
/// may not be in `cards`.
const SCHEMA_V8: &str = r#"
CREATE TABLE card_drops (
    card_id TEXT NOT NULL,  -- Scryfall printing id
    name    TEXT NOT NULL,
    PRIMARY KEY (name, card_id)
) WITHOUT ROWID;
"#;

/// User data: decks and the collection. Lives in its own database file
/// (see [`open_user`]), separate from the catalog, so rebuilding or deleting
/// the catalog never touches it. Applied in order; the user database's own
/// `PRAGMA user_version` counts them. Append only.
const USER_MIGRATIONS: &[&str] = &[
    USER_SCHEMA_V1,
    USER_SCHEMA_V2,
    USER_SCHEMA_V3,
    USER_SCHEMA_V4,
    USER_SCHEMA_V5,
    USER_SCHEMA_V6,
    USER_SCHEMA_V7,
    USER_SCHEMA_V8,
    USER_SCHEMA_V9,
    USER_SCHEMA_V10,
    USER_SCHEMA_V11,
    USER_SCHEMA_V12,
    USER_SCHEMA_V13,
    USER_SCHEMA_V14,
];

/// Schema version of a fully migrated user database.
pub const USER_SCHEMA_VERSION: usize = USER_MIGRATIONS.len();

/// Decks and collection.
///
/// Sync-ready conventions (see docs/ARCHITECTURE.md), on every table:
/// - `id` is a client-generated UUIDv7 ([`crate::ids::new_id`]).
/// - `created_at` / `updated_at` / `deleted_at` are Unix milliseconds
///   ([`crate::ids::now_ms`]). Every write sets `updated_at`.
/// - Deletes are soft: set `deleted_at` (and `updated_at`). Every read
///   filters `deleted_at IS NULL`. A soft-deleted slot row is revived (not
///   re-inserted) when the same card is added again, so the unique indexes
///   below can cover deleted rows too.
/// - No foreign keys into the catalog: cards are referenced by Scryfall
///   printing id (`card_id`) plus `oracle_id` (the card regardless of
///   printing; `coalesce(cards.oracle_id, cards.id)` from the catalog), so a
///   row stays meaningful if its printing disappears from a future catalog.
/// - Quantities are always > 0; a quantity set to 0 soft-deletes the row.
///
/// `decks.format` is a key of [`crate::model::format::ALL`] or NULL (no
/// format). `deck_cards.board` is a [`crate::model::Board`] key;
/// `collection_cards.finish` / `condition` are [`crate::model::Finish`] /
/// [`crate::model::Condition`] keys and `lang` a Scryfall language code.
const USER_SCHEMA_V1: &str = r#"
CREATE TABLE user_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE decks (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    format      TEXT,
    description TEXT NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    deleted_at  INTEGER
);

CREATE TABLE deck_cards (
    id         TEXT PRIMARY KEY,
    deck_id    TEXT NOT NULL REFERENCES decks (id),
    board      TEXT NOT NULL,
    card_id    TEXT NOT NULL,
    oracle_id  TEXT NOT NULL,
    quantity   INTEGER NOT NULL CHECK (quantity > 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER
);

CREATE UNIQUE INDEX deck_cards_slot ON deck_cards (deck_id, board, card_id);

CREATE TABLE collection_cards (
    id         TEXT PRIMARY KEY,
    card_id    TEXT NOT NULL,
    oracle_id  TEXT NOT NULL,
    finish     TEXT NOT NULL DEFAULT 'nonfoil',
    condition  TEXT NOT NULL DEFAULT 'nm',
    lang       TEXT NOT NULL DEFAULT 'en',
    quantity   INTEGER NOT NULL CHECK (quantity > 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER
);

CREATE UNIQUE INDEX collection_slot ON collection_cards (card_id, finish, condition, lang);
CREATE INDEX collection_oracle ON collection_cards (oracle_id);
"#;

/// Sync bookkeeping ([`crate::sync`]). Empty until the user signs in.
///
/// `sync_decks`, `sync_deck_cards` and `sync_collection` are the *base*: the
/// server's state as this device last saw it. What has to be sent is the
/// difference between the base and the tables above, so writes to those
/// need no bookkeeping. Rows are identified by what they are (a deck's id, a
/// slot's card, board, finish, …), never by a slot's row id, which is
/// private to the device.
///
/// - `sync_state` has at most one row. It outlives signing out, so signing
///   back into the same account resumes.
/// - `sync_outbox` is the batch being sent, kept until the server is known
///   to have it: a retry must resend the same changes under the same id.
/// - Base quantities are > 0; an empty slot has no row.
const USER_SCHEMA_V2: &str = r#"
CREATE TABLE sync_state (
    id             INTEGER PRIMARY KEY CHECK (id = 1),
    account_id     TEXT NOT NULL,
    email          TEXT NOT NULL,
    server_url     TEXT NOT NULL,
    -- Names this database's token in the token store.
    token_key      TEXT NOT NULL,
    signed_in      INTEGER NOT NULL,
    cursor         INTEGER NOT NULL DEFAULT 0,
    -- The server's epoch the cursor is from; changes when it's restored.
    epoch          TEXT,
    last_synced_at INTEGER
);

CREATE TABLE sync_outbox (
    id       INTEGER PRIMARY KEY CHECK (id = 1),
    batch_id TEXT NOT NULL,
    changes  TEXT NOT NULL
);

CREATE TABLE sync_decks (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    format      TEXT,
    description TEXT NOT NULL,
    deleted     INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE sync_deck_cards (
    deck_id  TEXT NOT NULL,
    board    TEXT NOT NULL,
    card_id  TEXT NOT NULL,
    quantity INTEGER NOT NULL CHECK (quantity > 0),
    PRIMARY KEY (deck_id, board, card_id)
) WITHOUT ROWID;

CREATE TABLE sync_collection (
    card_id   TEXT NOT NULL,
    finish    TEXT NOT NULL,
    condition TEXT NOT NULL,
    lang      TEXT NOT NULL,
    oracle_id TEXT NOT NULL,
    quantity  INTEGER NOT NULL CHECK (quantity > 0),
    PRIMARY KEY (card_id, finish, condition, lang)
) WITHOUT ROWID;
"#;

/// Friends ([`crate::friends`]): the signed-in account's last
/// [`scrollrack_protocol::Social`], and local, read-only copies of the
/// collections friends share. Empty while signed out: signing out, or into
/// another account, deletes every row.
///
/// These are caches of the server's state, replaced or deleted as it says,
/// so the conventions of user data don't apply: no row ids, no soft deletes,
/// nothing here is ever synced back. Friends' cards never go into
/// `collection_cards`.
///
/// - `social_profile` has at most one row, there once a refresh finished;
///   `visibility` is a [`scrollrack_protocol::Visibility`] key.
/// - `friends.shared_version` / `shared_epoch` are the friend's
///   [`scrollrack_protocol::SharedCollection`], both NULL when they don't
///   share. `collection_cursor` / `collection_epoch` say how far the local
///   copy is read (0 and NULL for none), `collection_synced_at` when it was
///   last brought up to date (NULL: no copy).
/// - `friend_collection` is that copy, keyed like `sync_collection`, with
///   the server's `updated_at`; quantities are > 0, an emptied slot has no
///   row. Rows go with their friend.
/// - `friend_requests.direction` is `incoming` or `outgoing`.
const USER_SCHEMA_V3: &str = r#"
CREATE TABLE social_profile (
    id           INTEGER PRIMARY KEY CHECK (id = 1),
    username     TEXT,
    visibility   TEXT NOT NULL,
    refreshed_at INTEGER NOT NULL
);

CREATE TABLE friends (
    id                   TEXT PRIMARY KEY,
    username             TEXT NOT NULL,
    since                INTEGER NOT NULL,
    shared_version       INTEGER,
    shared_epoch         TEXT,
    collection_cursor    INTEGER NOT NULL DEFAULT 0,
    collection_epoch     TEXT,
    collection_synced_at INTEGER
) WITHOUT ROWID;

CREATE TABLE friend_requests (
    direction  TEXT NOT NULL CHECK (direction IN ('incoming', 'outgoing')),
    id         TEXT NOT NULL,
    username   TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (direction, id)
) WITHOUT ROWID;

CREATE TABLE friend_blocks (
    id         TEXT PRIMARY KEY,
    username   TEXT NOT NULL,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE friend_collection (
    friend_id  TEXT NOT NULL REFERENCES friends (id) ON DELETE CASCADE,
    card_id    TEXT NOT NULL,
    finish     TEXT NOT NULL,
    condition  TEXT NOT NULL,
    lang       TEXT NOT NULL,
    oracle_id  TEXT NOT NULL,
    quantity   INTEGER NOT NULL CHECK (quantity > 0),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (friend_id, card_id, finish, condition, lang)
) WITHOUT ROWID;

CREATE INDEX friend_collection_oracle ON friend_collection (oracle_id);
"#;

/// `friends.copy_id` is random, and another one once the friend's copy is
/// deleted or they stop sharing: what was being fetched for the copy before
/// can't bring it back.
const USER_SCHEMA_V4: &str = r#"
ALTER TABLE friends ADD COLUMN copy_id INTEGER NOT NULL DEFAULT 0;
"#;

/// Groups of cards ([`crate::groups`]): binders, cards for sale, wishlists.
///
/// `card_groups` and `group_cards` follow the conventions of decks and their
/// cards above. A group's cards are identified like collection entries, by
/// printing, finish, condition and language.
///
/// - `card_groups.kind` is a [`crate::groups::Kind`] key and never changes.
/// - In a group of owned cards, an entry never has more copies than the
///   collection has of it: whatever writes to `collection_cards` calls
///   [`crate::groups::trim`].
/// - `sync_groups` and `sync_group_cards` are their base, like `sync_decks`
///   and `sync_deck_cards`.
const USER_SCHEMA_V5: &str = r#"
CREATE TABLE card_groups (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    kind       TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER
);

CREATE TABLE group_cards (
    id         TEXT PRIMARY KEY,
    group_id   TEXT NOT NULL REFERENCES card_groups (id),
    card_id    TEXT NOT NULL,
    oracle_id  TEXT NOT NULL,
    finish     TEXT NOT NULL,
    condition  TEXT NOT NULL,
    lang       TEXT NOT NULL,
    quantity   INTEGER NOT NULL CHECK (quantity > 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER
);

CREATE UNIQUE INDEX group_cards_slot
    ON group_cards (group_id, card_id, finish, condition, lang);
CREATE INDEX group_cards_card ON group_cards (card_id);

CREATE TABLE sync_groups (
    id      TEXT PRIMARY KEY,
    name    TEXT NOT NULL,
    kind    TEXT NOT NULL,
    deleted INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE sync_group_cards (
    group_id  TEXT NOT NULL,
    card_id   TEXT NOT NULL,
    finish    TEXT NOT NULL,
    condition TEXT NOT NULL,
    lang      TEXT NOT NULL,
    quantity  INTEGER NOT NULL CHECK (quantity > 0),
    PRIMARY KEY (group_id, card_id, finish, condition, lang)
) WITHOUT ROWID;
"#;

/// Friends' groups, which come with their collection: read-only copies like
/// `friend_collection`, up to the same `friends.collection_cursor`. A deleted
/// group has no row, and neither does what was in it. A group's cards don't
/// refer to it, as they may be read before it is.
///
/// Copies made before this have no groups: without an epoch, they are read
/// from the start.
const USER_SCHEMA_V6: &str = r#"
CREATE TABLE friend_groups (
    friend_id  TEXT NOT NULL REFERENCES friends (id) ON DELETE CASCADE,
    id         TEXT NOT NULL,
    name       TEXT NOT NULL,
    kind       TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (friend_id, id)
) WITHOUT ROWID;

CREATE TABLE friend_group_cards (
    friend_id  TEXT NOT NULL REFERENCES friends (id) ON DELETE CASCADE,
    group_id   TEXT NOT NULL,
    card_id    TEXT NOT NULL,
    finish     TEXT NOT NULL,
    condition  TEXT NOT NULL,
    lang       TEXT NOT NULL,
    oracle_id  TEXT NOT NULL,
    quantity   INTEGER NOT NULL CHECK (quantity > 0),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (friend_id, group_id, card_id, finish, condition, lang)
) WITHOUT ROWID;

UPDATE friends SET collection_epoch = NULL;
"#;

/// The user's profile ([`crate::profile`]). At most one row, there once
/// something was picked; `avatar_card_id` and `banner_card_id` are Scryfall
/// printing ids, whose art is used. Not synced yet.
const USER_SCHEMA_V7: &str = r#"
CREATE TABLE profile (
    id             INTEGER PRIMARY KEY CHECK (id = 1),
    avatar_card_id TEXT,
    banner_card_id TEXT,
    created_at     INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL
);
"#;

/// Those pictures belong to the account: cached with the rest of its profile
/// (see [`USER_SCHEMA_V3`]). Picks made before weren't tied to one.
const USER_SCHEMA_V8: &str = r#"
DROP TABLE profile;
ALTER TABLE social_profile ADD COLUMN avatar_card_id TEXT;
ALTER TABLE social_profile ADD COLUMN banner_card_id TEXT;
"#;

/// A deck slot has a finish ([`crate::model::Finish`] key), which is part of
/// what identifies it: foil and nonfoil copies of a printing are two slots.
/// The slots there were have been nonfoil all along, as far as prices went.
const USER_SCHEMA_V9: &str = r#"
ALTER TABLE deck_cards ADD COLUMN finish TEXT NOT NULL DEFAULT 'nonfoil';
DROP INDEX deck_cards_slot;
CREATE UNIQUE INDEX deck_cards_slot ON deck_cards (deck_id, board, card_id, finish);

ALTER TABLE sync_deck_cards RENAME TO old_sync_deck_cards;
CREATE TABLE sync_deck_cards (
    deck_id  TEXT NOT NULL,
    board    TEXT NOT NULL,
    card_id  TEXT NOT NULL,
    finish   TEXT NOT NULL,
    quantity INTEGER NOT NULL CHECK (quantity > 0),
    PRIMARY KEY (deck_id, board, card_id, finish)
) WITHOUT ROWID;
INSERT INTO sync_deck_cards (deck_id, board, card_id, finish, quantity)
SELECT deck_id, board, card_id, 'nonfoil', quantity FROM old_sync_deck_cards;
DROP TABLE old_sync_deck_cards;
"#;

/// `banner_card_id` is the printing whose art is behind the deck's header;
/// NULL for the one [`crate::decks::banner`] picks.
const USER_SCHEMA_V10: &str = r#"
ALTER TABLE decks ADD COLUMN banner_card_id TEXT;
ALTER TABLE sync_decks ADD COLUMN banner_card_id TEXT;
"#;

/// `banner_position` is what part of that art shows, in thousandths of the way
/// from its top to its bottom; NULL for the usual.
const USER_SCHEMA_V11: &str = r#"
ALTER TABLE decks ADD COLUMN banner_position INTEGER;
ALTER TABLE sync_decks ADD COLUMN banner_position INTEGER;
"#;

/// `public` is whether others can see the deck, once it's synced: see "Public
/// decks" in [`scrollrack_protocol`]. `social_decks` is how the account's public
/// decks were doing at the last refresh, one of the tables of
/// [`USER_SCHEMA_V3`].
const USER_SCHEMA_V12: &str = r#"
ALTER TABLE decks ADD COLUMN public INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sync_decks ADD COLUMN public INTEGER NOT NULL DEFAULT 0;
CREATE TABLE social_decks (
    deck_id  TEXT PRIMARY KEY,
    views    INTEGER NOT NULL,
    likes    INTEGER NOT NULL,
    comments INTEGER NOT NULL
) WITHOUT ROWID;
"#;

/// `bracket` is the number of the Commander bracket picked for the deck; NULL to
/// go by [`crate::bracket::estimate`].
const USER_SCHEMA_V13: &str = r#"
ALTER TABLE decks ADD COLUMN bracket INTEGER;
ALTER TABLE sync_decks ADD COLUMN bracket INTEGER;
"#;

/// `deck_categories` are the categories of a deck's cards
/// ([`crate::decks::categories`]): what each card is in the deck for, in the
/// user's words.
///
/// They belong to the card, so they stay when it changes printing, finish or
/// board, and also when it leaves the deck, for when it comes back. A card has
/// one row with all of them, a JSON array of names in order, and no row if it
/// has none. That row is all there is to know, so the conventions of
/// [`USER_SCHEMA_V1`] don't apply: no row id, times or soft deletes. What was
/// removed here is what `sync_deck_categories`, the base as in
/// [`USER_SCHEMA_V2`], still has.
///
/// The first change since there are apps that don't know of it: if they synced,
/// they skipped the categories set elsewhere. So everything is asked for once
/// more, from cursor 0. A batch that may have arrived keeps its id, and isn't
/// counted twice.
const USER_SCHEMA_V14: &str = r#"
CREATE TABLE deck_categories (
    deck_id    TEXT NOT NULL,
    oracle_id  TEXT NOT NULL,
    categories TEXT NOT NULL,
    PRIMARY KEY (deck_id, oracle_id)
) WITHOUT ROWID;
CREATE TABLE sync_deck_categories (
    deck_id    TEXT NOT NULL,
    oracle_id  TEXT NOT NULL,
    categories TEXT NOT NULL,
    PRIMARY KEY (deck_id, oracle_id)
) WITHOUT ROWID;
UPDATE sync_state SET cursor = 0;
"#;

/// Why [`open_user`] failed.
#[derive(Debug, thiserror::Error)]
pub enum UserOpenError {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    /// The catalog to attach doesn't exist (run `scrollrack import` first).
    #[error("card catalog not found at {0}")]
    CatalogMissing(PathBuf),
    #[error("catalog schema is version {found}, this build needs {expected}")]
    CatalogSchemaVersion { found: usize, expected: usize },
    /// It's left alone.
    #[error(
        "it was last used with a newer version of Scroll Rack. Update this one to open it (its \
         format is {found}, this version knows up to {expected})"
    )]
    UserSchemaTooNew { found: usize, expected: usize },
    /// No copy, no migration: the database is as it was.
    #[error(
        "it couldn't be copied, which Scroll Rack does before updating it: {0}.{hint} Nothing \
         was changed",
        hint = if .0.is_disk_full() { " Make some room on the disk, then try again." } else { "" }
    )]
    Backup(#[from] backup::Error),
}

/// Open (creating if needed) the user database at `user_path`, run its
/// migrations, and attach the card catalog at `catalog_path` read-only as
/// schema `catalog`.
///
/// Catalog tables are **not** in `main`, so SQL on this connection names
/// them unqualified (`cards`, `card_images`, …) and SQLite finds them in the
/// attached catalog; user tables are unqualified too. Writing that way also
/// works on [`open_user_in_memory`], where both live in `main`. Never write
/// `catalog.cards`. Everything that works on a catalog connection (search,
/// [`crate::cards`]) works on this one.
///
/// The catalog must exist and be at [`SCHEMA_VERSION`]. The search SQL
/// functions are registered.
pub fn open_user(
    user_path: impl AsRef<Path>,
    catalog_path: impl AsRef<Path>,
) -> Result<Connection, UserOpenError> {
    let catalog_path = catalog_path.as_ref();
    if !catalog_path.is_file() {
        return Err(UserOpenError::CatalogMissing(catalog_path.to_path_buf()));
    }
    let mut conn = Connection::open(user_path)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA cache_size = -65536;
         PRAGMA mmap_size = 268435456;
         PRAGMA temp_store = MEMORY;",
    )?;
    crate::search::functions::register(&conn)?;
    migrate_user(&mut conn)?;

    // A URI so the attachment itself is read-only.
    let uri = format!("file:{}?mode=ro", uri_path(catalog_path));
    conn.execute("ATTACH DATABASE ?1 AS catalog", [uri])?;
    let found: usize = conn.query_row("PRAGMA catalog.user_version", [], |r| r.get(0))?;
    if found != SCHEMA_VERSION {
        return Err(UserOpenError::CatalogSchemaVersion {
            found,
            expected: SCHEMA_VERSION,
        });
    }
    Ok(conn)
}

/// In-memory database with both the catalog and the user schema in `main`,
/// for tests: insert catalog rows like in a catalog test, then call the user
/// data APIs on the same connection.
pub fn open_user_in_memory() -> Result<Connection, UserOpenError> {
    let mut conn = open_in_memory()?;
    migrate_user(&mut conn)?;
    Ok(conn)
}

/// Percent-encode the characters that are special in an SQLite URI path.
fn uri_path(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = String::new();
    for c in abs.to_string_lossy().chars() {
        match c {
            '%' => out.push_str("%25"),
            '?' => out.push_str("%3f"),
            '#' => out.push_str("%23"),
            c => out.push(c),
        }
    }
    out
}

/// The user schema's version, 0 for a new database. It lives in
/// `user_meta.schema_version`, not `PRAGMA user_version`, so the user schema can
/// share a database with the catalog in tests.
fn user_version(conn: &Connection) -> rusqlite::Result<usize> {
    let has_meta: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM main.sqlite_master WHERE name = 'user_meta')",
        [],
        |r| r.get(0),
    )?;
    if !has_meta {
        return Ok(0);
    }
    conn.query_row(
        "SELECT coalesce((SELECT CAST(value AS INTEGER) FROM user_meta
                          WHERE key = 'schema_version'), 0)",
        [],
        |r| r.get(0),
    )
}

/// The user schema's version if it's from before `expected`, `None` if it's that.
fn older_version(conn: &Connection, expected: usize) -> Result<Option<usize>, UserOpenError> {
    let found = user_version(conn)?;
    if found > expected {
        return Err(UserOpenError::UserSchemaTooNew { found, expected });
    }
    Ok((found < expected).then_some(found))
}

/// Run the user migrations: all of them or none. A database with anything in it
/// is copied first, as it's the only one with the user's decks; see
/// [`backup`].
fn migrate_user(conn: &mut Connection) -> Result<(), UserOpenError> {
    migrate_user_with(conn, USER_MIGRATIONS)
}

fn migrate_user_with(conn: &mut Connection, migrations: &[&str]) -> Result<(), UserOpenError> {
    // The usual case, without locking anything.
    if older_version(conn, migrations.len())?.is_none() {
        return Ok(());
    }
    conn.busy_timeout(MIGRATION_WAIT)?;
    let migrated = run_user_migrations(conn, migrations);
    conn.busy_timeout(USUAL_WAIT)?;
    migrated
}

fn run_user_migrations(conn: &mut Connection, migrations: &[&str]) -> Result<(), UserOpenError> {
    let path = backup::file(conn);
    // From here on nobody else can write to it.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // The CLI or another window may have migrated it meanwhile.
    let Some(current) = older_version(&tx, migrations.len())? else {
        return Ok(());
    };
    let copy = match &path {
        Some(path) if current > 0 => Some(copy_before_update(path)?),
        _ => None,
    };
    let migrate = || {
        for sql in &migrations[current..] {
            tx.execute_batch(sql)?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO user_meta (key, value) VALUES ('schema_version', ?1)",
            [migrations.len().to_string()],
        )
    };
    let migrated = migrate().and_then(|_| tx.commit());
    if let Some(copy) = &copy
        && migrated.is_err()
    {
        // Still the same as the database. They would pile up at every start.
        let _ = std::fs::remove_file(copy);
    }
    migrated?;
    if let Some(path) = &path {
        backup::keep_newest(path, UPDATE, USER_BACKUPS);
    }
    Ok(())
}

/// Copy the user database at `path`, which is being migrated. On a connection of
/// its own, as the other one is in a transaction; nothing of that is in the copy.
fn copy_before_update(path: &Path) -> Result<PathBuf, backup::Error> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    backup::copy(&conn, path, UPDATE)
}

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    /// A read-only open can't migrate, so the database must already be at
    /// [`SCHEMA_VERSION`]. Opening it read-write once (e.g. by importing)
    /// upgrades an older one.
    #[error("catalog schema is version {found}, this build needs {expected}")]
    SchemaVersion { found: usize, expected: usize },
}

/// Open an existing, fully migrated database at `path` without ever writing
/// to it: never creates the file, runs no migrations, and rejects writes.
pub fn open_read_only(path: impl AsRef<Path>) -> Result<Connection, OpenError> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // Same read tuning as `open`; the journal mode is a property of the file.
    conn.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA cache_size = -65536;
         PRAGMA mmap_size = 268435456;
         PRAGMA temp_store = MEMORY;",
    )?;
    crate::search::functions::register(&conn)?;
    let found: usize = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if found != SCHEMA_VERSION {
        return Err(OpenError::SchemaVersion {
            found,
            expected: SCHEMA_VERSION,
        });
    }
    Ok(conn)
}

/// Open (creating if needed) the database at `path` and run migrations.
/// Every connection from this module has the search SQL functions
/// ([`crate::search::functions`]) registered; search needs them.
pub fn open(path: impl AsRef<Path>) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    // WAL + NORMAL is durable enough for a local cache and much faster.
    // A larger page cache, in-memory temp tables (search sorts/groups) and
    // memory-mapped reads keep searches fast on a long-lived connection.
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -65536;
         PRAGMA mmap_size = 268435456;
         PRAGMA temp_store = MEMORY;",
    )?;
    setup(conn)
}

/// In-memory database with the full schema, for tests.
pub fn open_in_memory() -> rusqlite::Result<Connection> {
    setup(Connection::open_in_memory()?)
}

fn setup(mut conn: Connection) -> rusqlite::Result<Connection> {
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    crate::search::functions::register(&conn)?;
    migrate(&mut conn)?;
    Ok(conn)
}

fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    migrate_to(conn, SCHEMA_VERSION)
}

/// A catalog as the version before this one made it.
#[cfg(any(test, feature = "sync-testkit"))]
pub fn create_outdated(path: &Path) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    crate::search::functions::register(&conn)?;
    migrate_to(&mut conn, SCHEMA_VERSION - 1)?;
    Ok(conn)
}

fn migrate_to(conn: &mut Connection, version: usize) -> rusqlite::Result<()> {
    let current: usize = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let steps = MIGRATIONS.iter().enumerate().take(version);
    for (i, step) in steps.skip(current) {
        let tx = conn.transaction()?;
        match step {
            Migration::Sql(sql) => tx.execute_batch(sql)?,
            Migration::Refold => refold(&tx)?,
        }
        // There's nothing imported before the first step.
        if i > 0 {
            tx.execute(
                "UPDATE meta SET value = substr(value, 1, instr(value, '-')) || ?1
                 WHERE key = 'catalog.source_file'",
                [OUTDATED],
            )?;
        }
        tx.pragma_update(None, "user_version", i + 1)?;
        tx.commit()?;
    }
    Ok(())
}

fn refold(tx: &Transaction) -> rusqlite::Result<()> {
    // Collect first, then update: don't modify a table under an open cursor.
    let cards: Vec<(String, String)> = tx
        .prepare("SELECT id, name FROM cards")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut update = tx.prepare("UPDATE cards SET name_folded = ?2 WHERE id = ?1")?;
    for (id, name) in cards {
        update.execute((id, text::fold(&name)))?;
    }

    let faces: Vec<(String, i64, String)> = tx
        .prepare("SELECT card_id, face_index, name FROM card_faces")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut update = tx
        .prepare("UPDATE card_faces SET name_folded = ?3 WHERE card_id = ?1 AND face_index = ?2")?;
    for (id, face, name) in faces {
        update.execute((id, face, text::fold(&name)))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_fresh_db() {
        let conn = open_in_memory().unwrap();
        let v: usize = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
    }

    fn temp_db(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("scrollrack-db-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("catalog.sqlite")
    }

    #[test]
    fn read_only_open() {
        let path = temp_db("ro");
        assert!(open_read_only(&path).is_err(), "must not create the file");
        assert!(!path.exists());

        open(&path)
            .unwrap()
            .execute("INSERT INTO meta (key, value) VALUES ('k', 'v')", [])
            .unwrap();
        let ro = open_read_only(&path).unwrap();
        let v: String = ro
            .query_row("SELECT value FROM meta WHERE key = 'k'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, "v");
        assert!(ro.execute("DELETE FROM meta", []).is_err());
        drop(ro);

        open(&path)
            .unwrap()
            .pragma_update(None, "user_version", 1)
            .unwrap();
        assert!(matches!(
            open_read_only(&path),
            Err(OpenError::SchemaVersion { found: 1, .. })
        ));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn user_db_attaches_catalog() {
        let cat = temp_db("user");
        let user = cat.with_file_name("user.sqlite");
        assert!(matches!(
            open_user(&user, &cat),
            Err(UserOpenError::CatalogMissing(_))
        ));
        open(&cat)
            .unwrap()
            .execute_batch(
                "INSERT INTO cards (id, oracle_id, name, name_folded, lang, layout, set_code,
                                    set_name, collector_number, rarity, released_at)
                 VALUES ('c', 'o', 'Opt', 'opt', 'en', 'normal', 'xln', 'Ixalan', '65',
                         'common', '2017-09-29')",
            )
            .unwrap();
        let conn = open_user(&user, &cat).unwrap();
        let name: String = conn
            .query_row("SELECT name FROM cards WHERE id = 'c'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Opt");
        conn.execute(
            "INSERT INTO decks (id, name, created_at, updated_at) VALUES ('d', 'D', 1, 1)",
            [],
        )
        .unwrap();
        assert!(
            conn.execute("DELETE FROM cards", []).is_err(),
            "catalog is read-only"
        );
        drop(conn);
        // Reopening keeps the data and doesn't re-run migrations.
        let conn = open_user(&user, &cat).unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM decks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        let _ = std::fs::remove_dir_all(cat.parent().unwrap());
    }

    /// Decks at `path`, as an app that only knew the first `version` migrations
    /// left them.
    fn older_user_db(path: &Path, version: usize) {
        let mut conn = Connection::open(path).unwrap();
        conn.execute_batch("PRAGMA journal_mode = WAL").unwrap();
        migrate_user_with(&mut conn, &USER_MIGRATIONS[..version]).unwrap();
        conn.execute(
            "INSERT INTO decks (id, name, created_at, updated_at) VALUES ('d', 'Burn', 1, 1)",
            [],
        )
        .unwrap();
    }

    fn deck_names(conn: &Connection) -> Vec<String> {
        conn.prepare("SELECT name FROM decks ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// The copies next to `path`, oldest first.
    fn copies(path: &Path, why: &str) -> Vec<PathBuf> {
        let start = format!("user-before-{why}-");
        let mut found: Vec<PathBuf> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(&start))
            .collect();
        found.sort();
        found
    }

    #[test]
    fn an_older_user_db_is_copied_before_it_is_migrated() {
        let cat = temp_db("copied");
        drop(open(&cat).unwrap());
        let user = cat.with_file_name("user.sqlite");
        older_user_db(&user, USER_SCHEMA_VERSION - 1);

        let conn = open_user(&user, &cat).unwrap();
        assert_eq!(user_version(&conn).unwrap(), USER_SCHEMA_VERSION);
        assert_eq!(deck_names(&conn), ["Burn"]);
        drop(conn);
        let made = copies(&user, UPDATE);
        assert_eq!(made.len(), 1);
        let copy = Connection::open(&made[0]).unwrap();
        assert_eq!(user_version(&copy).unwrap(), USER_SCHEMA_VERSION - 1);
        assert_eq!(deck_names(&copy), ["Burn"]);
        drop(copy);

        // Not again, nor for a new database.
        drop(open_user(&user, &cat).unwrap());
        assert_eq!(copies(&user, UPDATE), made);
        std::fs::remove_file(&made[0]).unwrap();
        let new = user.with_file_name("new.sqlite");
        drop(open_user(&new, &cat).unwrap());
        let left = std::fs::read_dir(cat.parent().unwrap()).unwrap();
        assert!(
            !left
                .flatten()
                .any(|f| f.file_name().to_string_lossy().contains("before"))
        );
        let _ = std::fs::remove_dir_all(cat.parent().unwrap());
    }

    #[test]
    fn a_copy_can_be_put_back() {
        let cat = temp_db("put-back");
        drop(open(&cat).unwrap());
        let user = cat.with_file_name("user.sqlite");
        older_user_db(&user, 5);
        let conn = open_user(&user, &cat).unwrap();
        conn.execute("DELETE FROM decks", []).unwrap();
        drop(conn);

        std::fs::rename(&copies(&user, UPDATE)[0], &user).unwrap();
        let conn = open_user(&user, &cat).unwrap();
        assert_eq!(user_version(&conn).unwrap(), USER_SCHEMA_VERSION);
        assert_eq!(deck_names(&conn), ["Burn"]);
        let _ = std::fs::remove_dir_all(cat.parent().unwrap());
    }

    #[test]
    fn only_the_newest_copies_are_kept() {
        let cat = temp_db("newest");
        drop(open(&cat).unwrap());
        let user = cat.with_file_name("user.sqlite");
        older_user_db(&user, 1);
        for (why, made) in [(UPDATE, 9), (UPDATE, 100), (UPDATE, 20), ("sign-in", 1)] {
            let name = format!("user-before-{why}-{made}.sqlite");
            std::fs::write(user.with_file_name(name), "").unwrap();
        }
        let other = user.with_file_name("user-before-update-notes.sqlite");
        std::fs::write(&other, "").unwrap();

        drop(open_user(&user, &cat).unwrap());
        let is_there = |made: &str| {
            let name = format!("user-before-{made}.sqlite");
            user.with_file_name(name).exists()
        };
        assert!(!is_there("update-9"), "the oldest");
        assert!(is_there("update-20") && is_there("update-100") && is_there("sign-in-1"));
        assert!(other.exists(), "not one of them");
        assert_eq!(copies(&user, UPDATE).len(), USER_BACKUPS + 1);
        let _ = std::fs::remove_dir_all(cat.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn without_a_copy_nothing_is_migrated() {
        use std::os::unix::fs::PermissionsExt as _;
        let cat = temp_db("no-copy");
        drop(open(&cat).unwrap());
        let dir = cat.parent().unwrap().join("user");
        std::fs::create_dir(&dir).unwrap();
        let user = dir.join("user.sqlite");
        older_user_db(&user, 4);
        // Open, so that the files SQLite needs next to it are there already.
        let open = Connection::open(&user).unwrap();
        assert_eq!(user_version(&open).unwrap(), 4);
        let allow = |mode| {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(0o500);
        let refused = open_user(&user, &cat).map(drop);
        allow(0o700);

        let Err(UserOpenError::Backup(_)) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(user_version(&open).unwrap(), 4);
        assert_eq!(deck_names(&open), ["Burn"]);
        assert_eq!(copies(&user, UPDATE), Vec::<PathBuf>::new());
        drop(open_user(&user, &cat).unwrap());
        let _ = std::fs::remove_dir_all(cat.parent().unwrap());
    }

    #[test]
    fn a_failed_migration_changes_nothing() {
        let user = temp_db("failed").with_file_name("user.sqlite");
        older_user_db(&user, 2);
        let mut conn = Connection::open(&user).unwrap();
        let before = [USER_SCHEMA_V1, USER_SCHEMA_V2, USER_SCHEMA_V3];
        let broken = [&before[..], &["UPDATE decks SET name = 'Lost'", "no SQL"]].concat();
        for _ in 0..2 {
            assert!(migrate_user_with(&mut conn, &broken).is_err());
            assert_eq!(user_version(&conn).unwrap(), 2);
            assert_eq!(deck_names(&conn), ["Burn"]);
            assert_eq!(copies(&user, UPDATE), Vec::<PathBuf>::new(), "it's no use");
        }
        migrate_user_with(&mut conn, &before).unwrap();
        assert_eq!(copies(&user, UPDATE).len(), 1);
        let _ = std::fs::remove_dir_all(user.parent().unwrap());
    }

    #[test]
    fn a_user_db_is_migrated_once() {
        let cat = temp_db("once");
        drop(open(&cat).unwrap());
        let user = cat.with_file_name("user.sqlite");
        older_user_db(&user, 3);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| assert_eq!(deck_names(&open_user(&user, &cat).unwrap()), ["Burn"]));
            }
        });
        assert_eq!(copies(&user, UPDATE).len(), 1);
        let _ = std::fs::remove_dir_all(cat.parent().unwrap());
    }

    #[test]
    fn a_newer_user_db_is_left_alone() {
        let cat = temp_db("newer");
        drop(open(&cat).unwrap());
        let user = cat.with_file_name("user.sqlite");
        let newer = USER_SCHEMA_VERSION + 1;
        drop(open_user(&user, &cat).unwrap());
        let set = "UPDATE user_meta SET value = ?1 WHERE key = 'schema_version'";
        let conn = Connection::open(&user).unwrap();
        conn.execute(set, [newer.to_string()]).unwrap();

        let error = open_user(&user, &cat).unwrap_err();
        assert!(error.to_string().contains("Update this one"), "{error}");
        assert_eq!(user_version(&conn).unwrap(), newer);
        let _ = std::fs::remove_dir_all(cat.parent().unwrap());
    }

    #[test]
    fn user_in_memory_has_both_schemas() {
        let conn = open_user_in_memory().unwrap();
        for t in [
            "cards",
            "decks",
            "deck_cards",
            "deck_categories",
            "collection_cards",
        ] {
            conn.prepare(&format!("SELECT * FROM {t}")).unwrap();
        }
    }

    #[test]
    fn user_v9_keeps_the_cards_as_nonfoil() {
        let mut conn = Connection::open_in_memory().unwrap();
        for sql in &USER_MIGRATIONS[..8] {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch(
            "INSERT OR REPLACE INTO user_meta (key, value) VALUES ('schema_version', '8');
             INSERT INTO decks (id, name, created_at, updated_at) VALUES ('d', 'D', 1, 1);
             INSERT INTO deck_cards (id, deck_id, board, card_id, oracle_id, quantity,
                                     created_at, updated_at)
             VALUES ('s', 'd', 'main', 'c', 'o', 4, 1, 1);
             INSERT INTO sync_deck_cards (deck_id, board, card_id, quantity)
             VALUES ('d', 'main', 'c', 3);",
        )
        .unwrap();
        migrate_user(&mut conn).unwrap();
        for (table, copies) in [("deck_cards", 4), ("sync_deck_cards", 3)] {
            let row: (String, u32) = conn
                .query_row(&format!("SELECT finish, quantity FROM {table}"), [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(row, ("nonfoil".to_string(), copies), "{table}");
        }
    }

    #[test]
    fn user_v14_asks_for_everything_again() {
        let mut conn = Connection::open_in_memory().unwrap();
        for sql in &USER_MIGRATIONS[..13] {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch(
            "INSERT OR REPLACE INTO user_meta (key, value) VALUES ('schema_version', '13');
             INSERT INTO sync_state (id, account_id, email, server_url, token_key, signed_in,
                                     cursor, epoch)
             VALUES (1, 'a', 'e', 's', 't', 1, 42, 'then');
             INSERT INTO sync_outbox (id, batch_id, changes) VALUES (1, 'b', '{}');",
        )
        .unwrap();
        migrate_user(&mut conn).unwrap();
        let sql = "SELECT cursor, epoch, batch_id FROM sync_state JOIN sync_outbox USING (id)";
        let (cursor, epoch, batch): (i64, String, String) = conn
            .query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!((cursor, &*epoch, &*batch), (0, "then", "b"));
    }

    #[test]
    fn v2_refolds_names() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        // Folded the old way (punctuation and spaces kept).
        conn.execute_batch(
            "INSERT INTO cards (id, name, name_folded, lang, layout, set_code, set_name,
                                collector_number, rarity, released_at)
             VALUES ('a', 'All-Fates Scroll', 'all-fates scroll', 'en', 'normal',
                     's', 'S', '1', 'rare', '2024-01-01'),
                    ('y', 'Y’shtola // Night''s', 'y’shtola // night''s', 'en', 'normal',
                     's', 'S', '2', 'rare', '2024-01-01');
             INSERT INTO card_faces (card_id, face_index, name, name_folded)
             VALUES ('y', 0, 'Y’shtola', 'y’shtola'), ('y', 1, 'Night''s', 'night''s');",
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let col = |sql: &str| -> Vec<String> {
            conn.prepare(sql)
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(
            col("SELECT name_folded FROM cards ORDER BY id"),
            ["allfatesscroll", "yshtolanights"]
        );
        assert_eq!(
            col("SELECT name_folded FROM card_faces ORDER BY face_index"),
            ["yshtola", "nights"]
        );
    }
}
