//! SQLite connection setup and schema migrations.

use std::path::Path;

use rusqlite::{Connection, OpenFlags, Transaction};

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
];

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
    let current: usize = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (i, step) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.transaction()?;
        match step {
            Migration::Sql(sql) => tx.execute_batch(sql)?,
            Migration::Refold => refold(&tx)?,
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
            std::env::temp_dir().join(format!("mooligan-db-test-{}-{name}", std::process::id()));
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
